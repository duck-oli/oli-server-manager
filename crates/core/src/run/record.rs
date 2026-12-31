//! The record of what a server uses, which it has in its own folder for other
//! programs to show: `performance\<day>.csv`, a line a minute while it runs.

use std::collections::{HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ};

use super::meter::spawn;
use crate::files::handles::{Identity, identity};
use crate::metrics::{NetRead, Usage};
use crate::schedule::{Clock, Local, WindowsClock};

/// The folder of the record, in a server's.
const FOLDER: &str = "performance";
/// The first line of a file, with the mark by which Excel knows its letters.
const HEADER: &str = "\u{FEFF}시각,CPU 평균(%),CPU 최고(%),메모리 평균(MB),메모리 최고(MB),보내기(KB/s),받기(KB/s),접속자\r\n";
/// The mark before the header.
const MARK: &str = "\u{FEFF}";
/// The days before today whose files stay.
const KEPT_DAYS: i64 = 30;
/// The most lines that wait to be written: those of a day.
const MOST_WAITING: usize = 24 * 60;
/// How long a line that waits is tried again, if no new one comes before.
const AGAIN: Duration = Duration::from_secs(60);
const MINUTE: Duration = Duration::from_secs(60);
const DAY: i64 = 24 * 60 * 60;

/// The files of a record that this run of the app has made: one of them that is
/// empty, or whose first line is torn, is ours too.
static MADE: Mutex<Vec<Identity>> = Mutex::new(Vec::new());

/// A line of the record, and the day whose file it goes into.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    day: String,
    line: String,
}

/// A value of a minute: its readings, each weighted by the time it is of.
#[derive(Default, Clone, Copy)]
struct Sum {
    seconds: f64,
    weighed: f64,
    most: f64,
}

impl Sum {
    fn take(&mut self, value: f64, time: Duration) {
        self.seconds += time.as_secs_f64();
        self.weighed += value * time.as_secs_f64();
        self.most = self.most.max(value);
    }

    /// `None` if nothing was read of it.
    fn mean(&self) -> Option<f64> {
        (self.seconds > 0.0).then_some(self.weighed / self.seconds)
    }
}

/// A minute of which something was read.
#[derive(Default, Clone, Copy)]
struct Minute {
    /// Counted from 1970, as the PC's clock had it.
    number: u64,
    cpu: Sum,
    memory: Sum,
    up: Sum,
    down: Sum,
    players: Sum,
}

impl Minute {
    fn begins(&self) -> Duration {
        MINUTE * u32::try_from(self.number).unwrap_or(u32::MAX)
    }

    fn row(&self, clock: &dyn Clock) -> Row {
        let Local {
            year,
            month,
            day,
            hour,
            minute,
            ..
        } = clock.local(UNIX_EPOCH + self.begins());
        let day = format!("{year:04}-{month:02}-{day:02}");
        let written = |value: Option<f64>, places: usize| {
            value.map_or_else(String::new, |value| format!("{value:.places$}"))
        };
        let most = |sum: &Sum| (sum.seconds > 0.0).then_some(sum.most);
        let kb = |sum: &Sum| sum.mean().map(|bytes| bytes / 1024.0);
        let players = written(self.players.mean(), 1);
        let line = format!(
            "{day} {hour:02}:{minute:02}:00,{},{},{},{},{},{},{}",
            written(self.cpu.mean(), 1),
            written(most(&self.cpu), 1),
            written(self.memory.mean(), 0),
            written(most(&self.memory), 0),
            written(kb(&self.up), 1),
            written(kb(&self.down), 1),
            players.strip_suffix(".0").unwrap_or(&players),
        );
        Row { day, line }
    }
}

/// How much of the time from `from` to `to` is in each minute.
fn minutes_of(from: Duration, to: Duration) -> impl Iterator<Item = (u64, Duration)> {
    let minute = |at: Duration| at.as_secs() / 60;
    // No reading is of more than a day.
    let from = from.max(to.saturating_sub(Duration::from_secs(DAY as u64)));
    (minute(from)..=minute(to)).filter_map(move |number| {
        let begins = Duration::from_secs(number * 60);
        let share = to.min(begins + MINUTE).saturating_sub(from.max(begins));
        (!share.is_zero()).then_some((number, share))
    })
}

/// The minutes of one run that are not written yet. All times are counted from
/// 1970.
#[derive(Default)]
struct Minutes {
    /// In the order they were begun.
    open: Vec<Minute>,
    /// When the last reading was.
    last: Option<Duration>,
    /// Up to when the network is told of, or is known not to be.
    net_told: Duration,
}

impl Minutes {
    /// Takes what was read at `at` of the time `over` before it, and gives the
    /// lines that nothing is to be added to any more.
    fn take(
        &mut self,
        clock: &dyn Clock,
        at: SystemTime,
        usage: Usage,
        over: Duration,
        net: NetRead,
        players: Option<u32>,
    ) -> Vec<Row> {
        let at = at.duration_since(UNIX_EPOCH).unwrap_or_default();
        let mut from = at.saturating_sub(over);
        // The two clocks do not go quite alike: what was counted is not counted
        // again. After a clock was set back further, it is.
        if let Some(last) = self.last.filter(|last| *last <= at) {
            from = from.max(last);
        }
        self.last = Some(at);
        if self.net_told.is_zero() || self.net_told > at {
            self.net_told = from;
        }
        for (number, share) in minutes_of(from, at) {
            let minute = self.minute(number);
            minute.cpu.take(usage.cpu.into(), share);
            minute.memory.take(usage.memory_mb.into(), share);
            if let Some(players) = players {
                minute.players.take(players.into(), share);
            }
        }
        match net {
            NetRead::New(net) => {
                // Also of the readings that waited for it.
                for (number, share) in minutes_of(self.net_told, at) {
                    if let Some(minute) = self.open.iter_mut().find(|of| of.number == number) {
                        minute.up.take(net.up as f64, share);
                        minute.down.take(net.down as f64, share);
                    }
                }
                self.net_told = at;
            }
            NetRead::Unknown => self.net_told = at,
            NetRead::Awaited => {}
        }
        let now = at.as_secs() / 60;
        let told = self.net_told;
        let is_done = |minute: &Minute| {
            let ends = minute.begins() + MINUTE;
            // One that lies ahead is of a clock that was set back since. What
            // the network does not tell within a minute is left out.
            minute.number > now || (minute.number < now && (told >= ends || at >= ends + MINUTE))
        };
        let (done, open): (Vec<Minute>, Vec<Minute>) = std::mem::take(&mut self.open)
            .into_iter()
            .partition(is_done);
        self.open = open;
        done.iter().map(|minute| minute.row(clock)).collect()
    }

    /// The run has ended: nothing more is added.
    fn end(&mut self, clock: &dyn Clock) -> Vec<Row> {
        let done = std::mem::take(self).open;
        done.iter().map(|minute| minute.row(clock)).collect()
    }

    fn minute(&mut self, number: u64) -> &mut Minute {
        let found = self.open.iter().position(|of| of.number == number);
        let at = found.unwrap_or_else(|| {
            self.open.push(Minute {
                number,
                ..Minute::default()
            });
            self.open.len() - 1
        });
        &mut self.open[at]
    }
}

/// The day a file of this name is the record of, counted from 1970.
fn day_of(name: &str) -> Option<i64> {
    let date = name.strip_suffix(".csv")?;
    let shaped = date.len() == 10
        && date.bytes().enumerate().all(|(at, byte)| match at {
            4 | 7 => byte == b'-',
            _ => byte.is_ascii_digit(),
        });
    if !shaped {
        return None;
    }
    let day = Local {
        year: date[..4].parse().ok()?,
        month: date[5..7].parse().ok()?,
        day: date[8..].parse().ok()?,
        weekday: 0,
        hour: 0,
        minute: 0,
        second: 0,
    };
    Some(day.since_epoch()?.div_euclid(DAY))
}

/// The folder of the record in `dir`, if it is one itself and no link.
fn folder_in(dir: &Path) -> io::Result<PathBuf> {
    let folder = dir.join(FOLDER);
    let found = fs::symlink_metadata(&folder)?;
    if !found.is_dir() || found.file_type().is_symlink() {
        return Err(ErrorKind::NotADirectory.into());
    }
    Ok(folder)
}

/// The first bytes of the file, as many as the header has or fewer.
fn head(file: &mut File) -> io::Result<Vec<u8>> {
    let mut head = Vec::new();
    Read::by_ref(file)
        .take(HEADER.len() as u64)
        .read_to_end(&mut head)?;
    Ok(head)
}

/// Whether a file that begins so begins with the whole first line of a record,
/// with the mark or without it, as some programs save it. By this a record is
/// told from another's file of its name.
fn begins_a_record(head: &[u8]) -> bool {
    let first = HEADER.trim_start_matches(MARK).trim_end();
    let head = head.strip_prefix(MARK.as_bytes()).unwrap_or(head);
    let rest = head.strip_prefix(first.as_bytes());
    rest.is_some_and(|rest| matches!(rest.first(), None | Some(b'\r' | b'\n')))
}

/// Whether a file that begins so has nothing in it but perhaps a part of the
/// first line.
fn is_unbegun(head: &[u8]) -> bool {
    HEADER.as_bytes().starts_with(head) && !begins_a_record(head)
}

fn made() -> MutexGuard<'static, Vec<Identity>> {
    MADE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether the file at `path`, which begins with `head`, is a record.
fn is_ours(path: &Path, head: &[u8]) -> bool {
    begins_a_record(head)
        || (is_unbegun(head) && identity(path).is_ok_and(|id| made().contains(&id)))
}

/// Whether there is a file at `path`, no link, that is a record. One that cannot
/// be read is not known to be one.
fn is_record_file(path: &Path) -> bool {
    let read = || File::open(path).and_then(|mut file| head(&mut file));
    fs::symlink_metadata(path).is_ok_and(|found| found.is_file())
        && read().is_ok_and(|head| is_ours(path, &head))
}

/// Appends the line to the file at `path`, which is open for no longer than
/// that. Tells whether the file was begun by it. Before each try to open it
/// `is_wanted` is asked, and if not nothing is opened: a drive can have held what
/// was before for long.
fn append(path: &Path, line: &str, put: &Put, is_wanted: &dyn Fn() -> bool) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(found) if !found.is_file() => return Err(ErrorKind::InvalidInput.into()),
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut options = OpenOptions::new();
    // Nobody else writes into it meanwhile: what is cut off again after a failed
    // write is only what this one added.
    options
        .read(true)
        .write(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE);
    if !is_wanted() {
        return Ok(false);
    }
    let (mut file, is_new) = match options.clone().create_new(true).open(path) {
        Ok(file) => (file, true),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            if !is_wanted() {
                return Ok(false);
            }
            (options.open(path)?, false)
        }
        Err(error) => return Err(error),
    };
    if is_new && let Ok(id) = identity(path) {
        made().push(id);
    }
    let written = write_line(path, &mut file, is_new, line, put);
    match written {
        // Its first line is whole: from now on it is told by that.
        Ok(true) => forget_made(identity(path).ok()),
        // One that this try made and could not begin is not to stand in the way
        // of a later one, also after a restart.
        Err(_) if is_new => {
            let id = identity(path).ok();
            drop(file);
            if fs::remove_file(path).is_ok() {
                forget_made(id);
            }
        }
        _ => {}
    }
    written
}

fn forget_made(id: Option<Identity>) {
    if let Some(id) = id {
        made().retain(|of| *of != id);
    }
}

/// The line into the file that `append` has open, after the header if that is not
/// whole yet. Tells whether it was not.
fn write_line(
    path: &Path,
    file: &mut File,
    is_new: bool,
    line: &str,
    put: &Put,
) -> io::Result<bool> {
    let head = head(file)?;
    if !is_new && !is_ours(path, &head) {
        return Err(ErrorKind::AlreadyExists.into());
    }
    let begins = is_unbegun(&head);
    let mut text = String::new();
    // What stays of the file if the line cannot be written whole.
    let mut kept = 0;
    if begins {
        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;
        text.push_str(HEADER);
    } else {
        kept = file.seek(SeekFrom::End(-1))? + 1;
        let mut last = [0];
        file.read_exact(&mut last)?;
        // The line before is torn.
        if last != *b"\n" {
            text.push_str("\r\n");
        }
    }
    text.push_str(line);
    text.push_str("\r\n");
    if let Err(error) = put(file, text.as_bytes()) {
        // Else the next try would give the line twice, or a part of it.
        let _ = file.set_len(kept);
        return Err(error);
    }
    Ok(begins)
}

/// Removes the records in `dir` that are older than they are kept, now that the
/// one of the day `begun` is begun.
fn prune(dir: &Path, clock: &dyn Clock, begun: i64) {
    let Ok(entries) = folder_in(dir).and_then(fs::read_dir) else {
        return;
    };
    let records: Vec<(i64, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let day = entry.file_name().to_str().and_then(day_of)?;
            is_record_file(&entry.path()).then(|| (day, entry.path()))
        })
        .collect();
    // Only while there is one of the days before it too: a clock that is far
    // ahead would else take all there is.
    let is_recent = |day: i64| (1..=KEPT_DAYS).contains(&(begun - day));
    if !records.iter().any(|(day, _)| is_recent(*day)) {
        return;
    }
    // Too old by both: a line that waited can begin the file of a day long past,
    // and the clock can be far ahead.
    let by = begun.min(today(clock));
    for (day, path) in records {
        if by - day > KEPT_DAYS {
            // One that is held goes another day.
            let _ = fs::remove_file(path);
        }
    }
}

/// Today by the clock of the PC, counted from 1970.
fn today(clock: &dyn Clock) -> i64 {
    let shown = clock.local(clock.now()).since_epoch().unwrap_or_default();
    shown.div_euclid(DAY)
}

/// How bytes get into a file.
type Put = dyn Fn(&mut File, &[u8]) -> io::Result<()> + Send + Sync;

/// What waits to be written into the folder of a server, shared by its meter and
/// the thread that writes. The lock is never held while a drive is asked, so the
/// meter does not wait.
pub(super) struct Queue {
    clock: Arc<dyn Clock>,
    put: Box<Put>,
    waiting: Mutex<Waiting>,
    /// Woken when there is something to do, and when the thread ends.
    changed: Condvar,
}

#[derive(Default)]
struct Waiting {
    /// The server folder the lines are for.
    dir: PathBuf,
    /// The oldest first, each with a number of its own.
    lines: VecDeque<(u64, Row)>,
    added: u64,
    /// Whether a server has been started, so that the folder is to be kept clean.
    started: bool,
    running: bool,
    /// Whether there is a thread.
    writing: bool,
    /// Whether there is something the thread has not looked at.
    news: bool,
    /// Whether the log has been told that lines wait.
    told: bool,
}

impl Waiting {
    /// The lines from now on are for `dir`. What waits for another folder is
    /// given up.
    fn aim(&mut self, dir: &Path) {
        if self.dir != dir {
            self.lines.clear();
            self.dir = dir.to_path_buf();
        }
    }

    /// The oldest goes if a day of lines waits already, also one that is being
    /// written.
    fn add(&mut self, row: Row) {
        if self.lines.len() == MOST_WAITING {
            self.lines.pop_front();
        }
        self.added += 1;
        self.lines.push_back((self.added, row));
    }
}

impl Queue {
    fn new(clock: Arc<dyn Clock>, put: Box<Put>) -> Queue {
        Queue {
            clock,
            put,
            waiting: Mutex::default(),
            changed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Gives the thread something to do, and starts one if there is none.
    fn tell(self: &Arc<Self>, mut waiting: MutexGuard<'_, Waiting>) {
        waiting.news = true;
        if !waiting.writing && (waiting.started || !waiting.lines.is_empty()) {
            let queue = self.clone();
            let name = "write the record of a server".to_string();
            waiting.writing = spawn(name, move || queue.keep_writing());
        }
        drop(waiting);
        self.changed.notify_all();
    }

    /// The thread of its own, which there is as long as the server runs: once it
    /// has stopped, what waits is tried one last time.
    fn keep_writing(&self) {
        loop {
            self.pass();
            let mut waiting = self.lock();
            if waiting.news {
                continue;
            }
            if !waiting.running {
                waiting.writing = false;
                drop(waiting);
                self.changed.notify_all();
                return;
            }
            if waiting.lines.is_empty() {
                drop(self.changed.wait(waiting));
            } else {
                drop(self.changed.wait_timeout(waiting, AGAIN));
            }
        }
    }

    /// Writes each line that waits, once. What cannot be written goes on waiting,
    /// and what comes after it in the same file with it.
    fn pass(&self) {
        let (started, dir) = {
            let mut waiting = self.lock();
            waiting.news = false;
            (std::mem::take(&mut waiting.started), waiting.dir.clone())
        };
        if started {
            prune(&dir, &*self.clock, today(&*self.clock));
        }
        let mut held = HashSet::new();
        let mut failed = None;
        loop {
            let waiting = self.lock();
            let next = waiting
                .lines
                .iter()
                .find(|(_, row)| !held.contains(&row.day));
            let Some((number, row)) = next.cloned() else {
                break;
            };
            let dir = waiting.dir.clone();
            drop(waiting);
            match self.put_row(&dir, &row, number) {
                Ok(()) => {
                    let mut waiting = self.lock();
                    if let Some(at) = waiting.lines.iter().position(|(of, _)| *of == number) {
                        waiting.lines.remove(at);
                    }
                }
                Err(error) => {
                    failed = Some(error.kind());
                    held.insert(row.day);
                }
            }
        }
        let mut waiting = self.lock();
        let news = failed.filter(|_| !waiting.told);
        waiting.told = failed.is_some() || (waiting.told && !waiting.lines.is_empty());
        // The log is on a drive too.
        drop(waiting);
        if let Some(kind) = news {
            tracing::warn!(%kind, "cannot write the record of the performance yet");
        }
    }

    /// Writes the line `number`, unless it was given up by now, as when its server
    /// was let go: what is at that place then may be another's.
    fn put_row(&self, dir: &Path, row: &Row, number: u64) -> io::Result<()> {
        // Never the server folder itself: one that is gone stays gone.
        match fs::create_dir(dir.join(FOLDER)) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error),
            _ => {}
        }
        let name = format!("{}.csv", row.day);
        let path = folder_in(dir)?.join(&name);
        let is_wanted = || self.lock().lines.iter().any(|(of, _)| *of == number);
        if append(&path, &row.line, &*self.put, &is_wanted)?
            && let Some(day) = day_of(&name)
        {
            prune(dir, &*self.clock, day);
        }
        Ok(())
    }

    /// Waits until there is no thread, or `until`. Tells whether there is none.
    pub(super) fn wait_ended(&self, until: Instant) -> bool {
        let left = until.saturating_duration_since(Instant::now());
        let waiting = self.lock();
        let ended = self
            .changed
            .wait_timeout_while(waiting, left, |waiting| waiting.writing);
        !ended.unwrap_or_else(PoisonError::into_inner).0.writing
    }

    /// Waits for the last try of a stopped server, until `until`. Gives the file
    /// it writes if a drive holds that still.
    pub(super) fn held_after(&self, until: Instant) -> Option<String> {
        if self.wait_ended(until) {
            return None;
        }
        let waiting = self.lock();
        let next = waiting.lines.front();
        Some(next.map_or(FOLDER.to_string(), |(_, row)| {
            format!("{FOLDER}/{}.csv", row.day)
        }))
    }

    /// The server is about to leave the list, or its folder to go: the last try
    /// of a stopped one is waited for, and what waits then is given up. Of one
    /// that runs nothing is: that it goes is refused.
    pub(super) fn give_up(&self, until: Instant) {
        if self.lock().running {
            return;
        }
        self.wait_ended(until);
        self.forget();
    }

    /// What waits is given up: its server is gone, or its folder is not what it
    /// was.
    pub(super) fn forget(&self) {
        let mut waiting = self.lock();
        waiting.lines.clear();
        waiting.started = false;
    }

    #[cfg(test)]
    pub(super) fn waits(&self) -> usize {
        self.lock().lines.len()
    }
}

/// The record of a server, as its meter keeps it. Nothing here touches a drive:
/// a thread does, which there is while the server runs.
pub(super) struct Record {
    minutes: Minutes,
    /// The folder of the run there is.
    dir: Option<PathBuf>,
    queue: Arc<Queue>,
}

impl Default for Record {
    fn default() -> Record {
        Record::with_clock(Arc::new(WindowsClock))
    }
}

impl Drop for Record {
    fn drop(&mut self) {
        self.end();
    }
}

impl Record {
    fn with_clock(clock: Arc<dyn Clock>) -> Record {
        Record::with(clock, Box::new(|file, bytes| file.write_all(bytes)))
    }

    /// One for which no time goes by. It stands in the middle of a minute: a reading
    /// that ends right after the full one would be of two.
    #[cfg(test)]
    pub(super) fn at_one_moment() -> Record {
        struct Stands(SystemTime);
        impl Clock for Stands {
            fn now(&self) -> SystemTime {
                self.0
            }
            fn local(&self, at: SystemTime) -> Local {
                WindowsClock.local(at)
            }
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let half = Duration::from_secs(now.as_secs() / 60 * 60 + 30);
        Record::with_clock(Arc::new(Stands(UNIX_EPOCH + half)))
    }

    fn with(clock: Arc<dyn Clock>, put: Box<Put>) -> Record {
        Record {
            minutes: Minutes::default(),
            dir: None,
            queue: Arc::new(Queue::new(clock, put)),
        }
    }

    /// A server has been started in `dir`.
    pub(super) fn start(&mut self, dir: &Path) {
        self.end();
        self.dir = Some(dir.to_path_buf());
        let mut waiting = self.queue.lock();
        waiting.aim(dir);
        waiting.running = true;
        waiting.started = true;
        self.queue.tell(waiting);
    }

    /// What was read of it now, of the time `over` before.
    pub(super) fn read(
        &mut self,
        usage: Usage,
        over: Duration,
        net: NetRead,
        players: Option<u32>,
    ) {
        if self.dir.is_none() {
            return;
        }
        let clock = &*self.queue.clock;
        let rows = self
            .minutes
            .take(clock, clock.now(), usage, over, net, players);
        if rows.is_empty() {
            return;
        }
        let mut waiting = self.queue.lock();
        rows.into_iter().for_each(|row| waiting.add(row));
        self.queue.tell(waiting);
    }

    /// It runs no more.
    pub(super) fn end(&mut self) {
        if self.dir.take().is_none() {
            return;
        }
        let rows = self.minutes.end(&*self.queue.clock);
        let mut waiting = self.queue.lock();
        rows.into_iter().for_each(|row| waiting.add(row));
        waiting.running = false;
        self.queue.tell(waiting);
    }

    /// What waits to be written, and its thread.
    pub(super) fn queue(&self) -> Arc<Queue> {
        self.queue.clone()
    }

    /// Ends the run, and gives what to wait for until the last lines are written.
    pub(super) fn close(&mut self) -> Arc<Queue> {
        self.end();
        self.queue()
    }
}

/// Whether the place `at`, below the server folder `root` with `/` in it, is a
/// file of the record: a file in its folder, named as a day, that is one by what
/// is in it.
pub(crate) fn is_record(root: &Path, at: &str) -> bool {
    let is_named = at.split_once('/').is_some_and(|(folder, name)| {
        folder.eq_ignore_ascii_case(FOLDER) && day_of(name).is_some()
    });
    let path = || {
        let mut path = root.to_path_buf();
        path.extend(at.split('/'));
        path
    };
    is_named && is_record_file(&path())
}

/// The files of the record in the server folder `root`, spelled as they are, for
/// a restore to leave: a dated one that cannot be read at this moment counts as
/// one, since it may well be.
pub(crate) fn there(root: &Path) -> Vec<String> {
    let mut places = Vec::new();
    for folder in fs::read_dir(root).into_iter().flatten().flatten() {
        let name = folder.file_name();
        let Some(name) = name.to_str() else { continue };
        // A link is no folder here.
        if !name.eq_ignore_ascii_case(FOLDER) || !folder.file_type().is_ok_and(|of| of.is_dir()) {
            continue;
        }
        for file in fs::read_dir(folder.path()).into_iter().flatten().flatten() {
            let of = file.file_name();
            let Some(of) = of.to_str() else { continue };
            let path = file.path();
            let may_be = || match File::open(&path).and_then(|mut file| head(&mut file)) {
                Ok(head) => is_ours(&path, &head),
                Err(_) => true,
            };
            if day_of(of).is_some() && file.file_type().is_ok_and(|kind| kind.is_file()) && may_be()
            {
                places.push(format!("{name}/{of}"));
            }
        }
    }
    places
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::windows::fs::OpenOptionsExt;
    use std::process::Command;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::UNIX_EPOCH;

    use super::*;
    use crate::metrics::Net;

    /// A clock that shows UTC and stands where the test put it.
    struct Wall(Mutex<SystemTime>);

    impl Wall {
        fn at(shown: &str) -> Arc<Wall> {
            Arc::new(Wall(Mutex::new(time(shown))))
        }

        fn set(&self, shown: &str) {
            *self.0.lock().unwrap() = time(shown);
        }
    }

    impl Clock for Wall {
        fn now(&self) -> SystemTime {
            *self.0.lock().unwrap()
        }

        fn local(&self, at: SystemTime) -> Local {
            Local::after_epoch(at.duration_since(UNIX_EPOCH).unwrap().as_secs() as i64)
        }
    }

    /// `2026-12-29 18:40:00`, also with a part of a second.
    fn time(shown: &str) -> SystemTime {
        let number = |from: usize, to: usize| shown[from..to].parse::<u32>().unwrap();
        let local = Local {
            year: number(0, 4) as i32,
            month: number(5, 7) as u8,
            day: number(8, 10) as u8,
            weekday: 0,
            hour: number(11, 13) as u8,
            minute: number(14, 16) as u8,
            second: number(17, 19) as u8,
        };
        let part = shown[19..].parse::<f64>().unwrap_or(0.0);
        UNIX_EPOCH
            + Duration::from_secs(local.since_epoch().unwrap() as u64)
            + Duration::from_secs_f64(part)
    }

    fn secs(seconds: f64) -> Duration {
        Duration::from_secs_f64(seconds)
    }

    /// Minutes that are read into, and the lines they gave.
    struct Read {
        clock: Arc<Wall>,
        minutes: Minutes,
        lines: Vec<String>,
    }

    impl Read {
        fn new() -> Read {
            Read {
                clock: Wall::at("2026-12-29 00:00:00"),
                minutes: Minutes::default(),
                lines: Vec::new(),
            }
        }

        fn take(
            &mut self,
            at: &str,
            over: f64,
            cpu: f32,
            memory_mb: u32,
            net: NetRead,
            players: u32,
        ) {
            let usage = Usage {
                cpu,
                memory_mb,
                net: None,
            };
            let players = Some(players);
            let rows = self
                .minutes
                .take(&*self.clock, time(at), usage, secs(over), net, players);
            self.keep(rows);
        }

        fn end(&mut self) {
            let rows = self.minutes.end(&*self.clock);
            self.keep(rows);
        }

        fn keep(&mut self, rows: Vec<Row>) {
            for row in rows {
                assert_eq!(row.day, row.line[..10]);
                self.lines.push(row.line);
            }
        }
    }

    fn net(up: u64, down: u64) -> NetRead {
        NetRead::New(Net { up, down })
    }

    #[test]
    fn a_minute_of_several_paces_is_weighted_by_time() {
        let mut read = Read::new();
        // Half a second at 100, then 4.5 at 10, then 5 at 0.
        read.take(
            "2026-12-29 18:40:00.5",
            0.5,
            100.0,
            1000,
            net(10240, 2048),
            1,
        );
        read.take("2026-12-29 18:40:05", 4.5, 10.0, 2000, net(0, 0), 1);
        read.take("2026-12-29 18:40:10", 5.0, 0.0, 1000, net(1024, 1024), 3);
        assert!(read.lines.is_empty(), "{:?}", read.lines);
        read.end();
        // 95 / 10, and 1500 of 10 s at 2000 for 4.5 of them.
        assert_eq!(
            read.lines,
            ["2026-12-29 18:40:00,9.5,100.0,1450,2000,1.0,0.6,2"]
        );
    }

    #[test]
    fn a_reading_across_two_minutes_counts_in_each_for_its_time() {
        let mut read = Read::new();
        read.take("2026-12-29 18:40:59", 1.0, 10.0, 100, NetRead::Unknown, 0);
        read.take("2026-12-29 18:41:03", 4.0, 50.0, 200, NetRead::Unknown, 0);
        // The first minute is over.
        assert_eq!(read.lines, ["2026-12-29 18:40:00,30.0,50.0,150,200,,,0"]);
        read.end();
        assert_eq!(read.lines[1], "2026-12-29 18:41:00,50.0,50.0,200,200,,,0");
    }

    #[test]
    fn a_minute_a_server_starts_and_ends_in_has_what_was_read_of_it() {
        let mut read = Read::new();
        read.take("2026-12-29 18:40:30", 1.0, 5.0, 512, NetRead::Unknown, 0);
        read.end();
        read.end();
        assert_eq!(read.lines, ["2026-12-29 18:40:00,5.0,5.0,512,512,,,0"]);
        // One of which nothing was read has no line.
        let mut read = Read::new();
        read.end();
        assert!(read.lines.is_empty());
    }

    #[test]
    fn the_minutes_before_and_after_midnight_are_of_two_days() {
        let mut read = Read::new();
        read.take("2026-12-29 23:59:59", 1.0, 1.0, 1, NetRead::Unknown, 0);
        read.take("2026-12-30 00:00:01", 2.0, 3.0, 1, NetRead::Unknown, 0);
        read.end();
        assert_eq!(
            read.lines,
            [
                "2026-12-29 23:59:00,2.0,3.0,1,1,,,0",
                "2026-12-30 00:00:00,3.0,3.0,1,1,,,0",
            ]
        );
    }

    #[test]
    fn the_time_the_pc_slept_has_no_line() {
        let mut read = Read::new();
        read.take("2026-12-29 18:40:10", 1.0, 1.0, 1, NetRead::Unknown, 0);
        // Awake for two seconds of the five minutes.
        read.take("2026-12-29 18:45:10", 2.0, 3.0, 1, NetRead::Unknown, 0);
        read.end();
        assert_eq!(
            read.lines,
            [
                "2026-12-29 18:40:00,1.0,1.0,1,1,,,0",
                "2026-12-29 18:45:00,3.0,3.0,1,1,,,0",
            ]
        );
    }

    #[test]
    fn a_value_that_is_not_known_is_empty_and_counts_for_nothing() {
        let mut read = Read::new();
        read.take("2026-12-29 18:40:10", 10.0, 1.0, 1, NetRead::Unknown, 0);
        read.take("2026-12-29 18:40:20", 10.0, 1.0, 1, net(2048, 0), 0);
        read.end();
        // A 0 that was read is one.
        assert_eq!(read.lines, ["2026-12-29 18:40:00,1.0,1.0,1,1,2.0,0.0,0"]);
    }

    #[test]
    fn a_minute_waits_for_what_the_network_tells_of_it_later() {
        let mut read = Read::new();
        read.take("2026-12-29 18:40:50", 1.0, 1.0, 1, net(0, 0), 0);
        read.take("2026-12-29 18:41:01", 11.0, 1.0, 1, NetRead::Awaited, 0);
        assert!(read.lines.is_empty(), "{:?}", read.lines);
        // Of the 12 s since the last report.
        read.take("2026-12-29 18:41:02", 1.0, 1.0, 1, net(12288, 1024), 0);
        assert_eq!(
            read.lines,
            // 1 s at nothing and 10 at 12.
            ["2026-12-29 18:40:00,1.0,1.0,1,1,10.9,0.9,0"]
        );
    }

    #[test]
    fn a_minute_does_not_wait_for_ever_for_the_network() {
        let mut read = Read::new();
        read.take("2026-12-29 18:40:59", 1.0, 1.0, 1, NetRead::Awaited, 0);
        read.take("2026-12-29 18:42:00", 61.0, 1.0, 1, NetRead::Awaited, 0);
        assert_eq!(read.lines, ["2026-12-29 18:40:00,1.0,1.0,1,1,,,0"]);
    }

    #[test]
    fn a_reading_that_seems_to_begin_before_the_last_makes_no_second_line() {
        let mut read = Read::new();
        read.take("2026-12-29 18:41:00.01", 0.5, 1.0, 1, NetRead::Unknown, 0);
        // The two clocks do not go quite alike.
        read.take("2026-12-29 18:41:00.5", 0.5, 1.0, 1, NetRead::Unknown, 0);
        read.end();
        let minutes: Vec<&str> = read.lines.iter().map(|line| &line[11..19]).collect();
        assert_eq!(minutes, ["18:40:00", "18:41:00"]);
    }

    #[test]
    fn players_that_nothing_has_told_of_are_empty() {
        let mut read = Read::new();
        let usage = Usage::default();
        let clock = read.clock.clone();
        let mut take = |at: &str, players| {
            let at = time(at);
            let rows = read
                .minutes
                .take(&*clock, at, usage, secs(10.0), NetRead::Unknown, players);
            read.keep(rows);
        };
        take("2026-12-29 18:40:10", None);
        take("2026-12-29 18:41:10", None);
        take("2026-12-29 18:41:20", Some(2));
        read.end();
        assert_eq!(
            read.lines,
            [
                "2026-12-29 18:40:00,0.0,0.0,0,0,,,",
                // Of the time it was told.
                "2026-12-29 18:41:00,0.0,0.0,0,0,,,2",
            ]
        );
    }

    #[test]
    fn after_a_clock_was_set_back_lines_are_appended() {
        let mut read = Read::new();
        read.take("2026-12-29 18:40:30", 1.0, 1.0, 1, NetRead::Unknown, 0);
        read.take("2026-12-29 17:40:31", 1.0, 2.0, 1, NetRead::Unknown, 0);
        read.end();
        assert_eq!(
            read.lines,
            [
                "2026-12-29 18:40:00,1.0,1.0,1,1,,,0",
                "2026-12-29 17:40:00,2.0,2.0,1,1,,,0",
            ]
        );
    }

    /// A server folder and what waits to be written into it.
    struct Folder {
        dir: tempfile::TempDir,
        clock: Arc<Wall>,
        queue: Queue,
    }

    impl Folder {
        fn new() -> Folder {
            let clock = Wall::at("2026-12-29 18:41:00");
            Folder {
                dir: tempfile::tempdir().unwrap(),
                queue: Queue::new(clock.clone(), Box::new(|file, bytes| file.write_all(bytes))),
                clock,
            }
        }

        fn server(&self) -> PathBuf {
            self.dir.path().join("server")
        }

        fn made() -> Folder {
            let folder = Folder::new();
            fs::create_dir(folder.server()).unwrap();
            folder
        }

        fn add(&mut self, day: &str, line: &str) {
            let row = Row {
                day: day.to_string(),
                line: line.to_string(),
            };
            let dir = self.server();
            let mut waiting = self.queue.lock();
            waiting.aim(&dir);
            waiting.add(row);
            drop(waiting);
            self.queue.pass();
        }

        /// A server is started in it.
        fn started(&mut self) {
            let dir = self.server();
            let mut waiting = self.queue.lock();
            waiting.aim(&dir);
            waiting.started = true;
            drop(waiting);
            self.queue.pass();
        }

        fn path(&self, name: &str) -> PathBuf {
            self.server().join("performance").join(name)
        }

        fn file(&self, name: &str) -> String {
            fs::read_to_string(self.path(name)).unwrap()
        }

        fn put(&self, name: &str, text: &str) {
            fs::create_dir_all(self.path(name).parent().unwrap()).unwrap();
            fs::write(self.path(name), text).unwrap();
        }

        fn names(&self) -> Vec<String> {
            let entries = fs::read_dir(self.server().join("performance")).unwrap();
            let mut names: Vec<String> = entries
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }

    const DAY: &str = "2026-12-29";
    const FILE: &str = "2026-12-29.csv";

    #[test]
    fn a_file_begins_with_its_header_and_takes_line_after_line() {
        let mut folder = Folder::made();
        folder.add(DAY, "one");
        folder.add(DAY, "two");
        assert_eq!(folder.file(FILE), format!("{HEADER}one\r\ntwo\r\n"));
        assert!(
            folder
                .file(FILE)
                .as_bytes()
                .starts_with(&[0xEF, 0xBB, 0xBF])
        );
        folder.add("2026-12-30", "three");
        assert_eq!(folder.file("2026-12-30.csv"), format!("{HEADER}three\r\n"));
    }

    #[test]
    fn what_cannot_be_written_waits_and_goes_with_the_next() {
        let mut folder = Folder::made();
        folder.add(DAY, "one");
        // As Excel holds it: others may read it.
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(folder.path(FILE))
            .unwrap();
        folder.add(DAY, "two");
        folder.add(DAY, "three");
        assert_eq!(folder.file(FILE), format!("{HEADER}one\r\n"));
        // Another day is not held up by it.
        folder.add("2026-12-30", "next day");
        assert_eq!(
            folder.file("2026-12-30.csv"),
            format!("{HEADER}next day\r\n")
        );
        drop(held);
        folder.queue.pass();
        assert_eq!(
            folder.file(FILE),
            format!("{HEADER}one\r\ntwo\r\nthree\r\n")
        );
        folder.queue.pass();
        assert_eq!(
            folder.file(FILE),
            format!("{HEADER}one\r\ntwo\r\nthree\r\n")
        );
    }

    #[test]
    fn a_folder_that_is_gone_is_not_made_again() {
        let mut folder = Folder::new();
        folder.add(DAY, "one");
        assert!(!folder.server().exists());
        fs::create_dir(folder.server()).unwrap();
        folder.queue.pass();
        assert_eq!(folder.file(FILE), format!("{HEADER}one\r\n"));
    }

    #[test]
    fn no_more_than_a_day_of_lines_waits() {
        let mut folder = Folder::new();
        for number in 0..24 * 60 + 2 {
            folder.add(DAY, &number.to_string());
        }
        fs::create_dir(folder.server()).unwrap();
        folder.queue.pass();
        let text = folder.file(FILE);
        assert_eq!(text.lines().count(), 1 + 24 * 60);
        assert_eq!(text.lines().nth(1), Some("2"));
    }

    #[test]
    fn a_line_after_a_torn_one_begins_on_its_own() {
        let mut folder = Folder::made();
        folder.put(FILE, &format!("{HEADER}one\r\nhalf a li"));
        folder.add(DAY, "two");
        assert_eq!(
            folder.file(FILE),
            format!("{HEADER}one\r\nhalf a li\r\ntwo\r\n")
        );
    }

    #[test]
    fn a_record_begins_with_the_whole_first_line() {
        let mut folder = Folder::made();
        // Of the same first columns.
        let theirs = "\u{FEFF}시각,CPU 평균(%),온도\r\n";
        let longer = format!("{},온도\r\n", HEADER.trim_end());
        folder.put(FILE, theirs);
        folder.put("2020-01-01.csv", theirs);
        folder.put("2020-01-02.csv", &longer);
        folder.put("2026-12-28.csv", HEADER);
        folder.started();
        folder.add(DAY, "one");
        assert_eq!(folder.file(FILE), theirs);
        assert_eq!(folder.file("2020-01-01.csv"), theirs);
        assert_eq!(folder.file("2020-01-02.csv"), longer);
        // Also without the mark, as some programs save it.
        let unmarked = &HEADER["\u{FEFF}".len()..];
        folder.put("2026-12-30.csv", unmarked);
        folder.add("2026-12-30", "two");
        assert_eq!(folder.file("2026-12-30.csv"), format!("{unmarked}two\r\n"));
    }

    #[test]
    fn an_empty_or_torn_file_of_another_is_left_alone() {
        let mut folder = Folder::made();
        folder.put(FILE, "");
        folder.put("2026-12-30.csv", &HEADER[..9]);
        folder.put("2020-01-01.csv", "");
        folder.put("2026-12-28.csv", HEADER);
        folder.started();
        folder.add(DAY, "one");
        folder.add("2026-12-30", "two");
        assert_eq!(folder.file(FILE), "");
        assert_eq!(folder.file("2026-12-30.csv"), &HEADER[..9]);
        assert!(folder.path("2020-01-01.csv").exists());
        let place = "performance/2026-12-29.csv";
        assert!(!is_record(&folder.server(), place));
    }

    #[test]
    fn a_file_is_known_as_made_by_this_run_only_until_its_first_line_is_whole() {
        let mut folder = Folder::made();
        let place = "performance/2026-12-29.csv";
        folder.add(DAY, "one");
        // Emptied by someone else: it could be any file of this name now.
        fs::write(folder.path(FILE), "").unwrap();
        assert!(!is_record(&folder.server(), place));
        folder.add(DAY, "two");
        assert_eq!(folder.file(FILE), "");
    }

    #[test]
    fn a_file_that_could_not_be_begun_nor_removed_is_still_a_record() {
        let mut folder = Folder::made();
        let place = "performance/2026-12-29.csv";
        let held = Arc::new(Mutex::new(None));
        let (holds, path) = (held.clone(), folder.path(FILE));
        folder.queue.put = Box::new(move |file, bytes| {
            // Another reads it and shares no removal.
            let reader = fs::OpenOptions::new()
                .read(true)
                .share_mode(3)
                .open(&path)?;
            *holds.lock().unwrap() = Some(reader);
            file.write_all(&bytes[..9])?;
            Err(ErrorKind::StorageFull.into())
        });
        folder.add(DAY, "one");
        assert_eq!(folder.file(FILE), "");
        assert!(is_record(&folder.server(), place));
        held.lock().unwrap().take();
        folder.queue.put = Box::new(|file, bytes| file.write_all(bytes));
        folder.queue.pass();
        assert_eq!(folder.file(FILE), format!("{HEADER}one\r\n"));
    }

    #[test]
    fn nobody_else_writes_into_a_file_while_a_line_is_appended() {
        let mut folder = Folder::made();
        folder.add(DAY, "one");
        let refused = Arc::new(AtomicBool::new(false));
        let (tells, path) = (refused.clone(), folder.path(FILE));
        folder.queue.put = Box::new(move |file, bytes| {
            let other = fs::OpenOptions::new().append(true).open(&path);
            tells.store(other.is_err(), Ordering::SeqCst);
            // Reading it goes on.
            fs::read(&path)?;
            file.write_all(bytes)
        });
        folder.add(DAY, "two");
        assert!(refused.load(Ordering::SeqCst));
        assert_eq!(folder.file(FILE), format!("{HEADER}one\r\ntwo\r\n"));
    }

    #[test]
    fn for_a_restore_a_dated_file_that_cannot_be_read_counts_as_a_record() {
        let folder = Folder::made();
        folder.put(FILE, "anything");
        folder.put("config.yml", "");
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(folder.path(FILE))
            .unwrap();
        assert_eq!(there(&folder.server()), ["performance/2026-12-29.csv"]);
        // A backup does not take it for one: it tries to read it.
        assert!(!is_record(&folder.server(), "performance/2026-12-29.csv"));
        drop(held);
        assert!(there(&folder.server()).is_empty());
    }

    fn junction(link: &Path, to: &Path) {
        let plain = |path: &Path| path.components().collect::<PathBuf>();
        let made = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([plain(link), plain(to)])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }

    #[test]
    fn a_link_is_not_followed() {
        let mut folder = Folder::made();
        let elsewhere = folder.dir.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::write(elsewhere.join("2020-01-01.csv"), HEADER).unwrap();
        junction(&folder.server().join("performance"), &elsewhere);
        folder.started();
        folder.add(DAY, "one");
        let left: Vec<_> = fs::read_dir(&elsewhere)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, ["2020-01-01.csv"]);
        assert!(there(&folder.server()).is_empty());
    }

    #[test]
    fn a_file_of_that_name_stays_as_it_is() {
        let mut folder = Folder::made();
        let file = folder.server().join("performance");
        fs::write(&file, "of a plugin").unwrap();
        folder.started();
        folder.add(DAY, "one");
        assert_eq!(fs::read_to_string(&file).unwrap(), "of a plugin");
    }

    #[test]
    fn what_others_have_in_the_folder_is_neither_changed_nor_deleted() {
        let mut folder = Folder::made();
        folder.put("config.yml", "a: 1");
        folder.put(FILE, "a plugin's, named like a day");
        folder.put("2020-01-01.csv", "and an old one of it");
        folder.started();
        folder.add(DAY, "one");
        folder.add("2026-12-30", "two");
        assert_eq!(folder.file("config.yml"), "a: 1");
        assert_eq!(folder.file(FILE), "a plugin's, named like a day");
        assert_eq!(folder.file("2020-01-01.csv"), "and an old one of it");
    }

    #[test]
    fn files_older_than_30_days_go_when_a_server_starts_and_a_day_begins() {
        let mut folder = Folder::made();
        let others = [
            "2020-01-01.CSV",
            "2020-01-01.csv.bak",
            "2020-1-1.csv",
            "2020-02-30.csv",
            "x2020-01-01.csv",
        ];
        for name in others {
            folder.put(name, HEADER);
        }
        folder.put("2026-11-28.csv", HEADER);
        folder.put("2026-11-29.csv", HEADER);
        folder.put("2026-12-28.csv", HEADER);
        fs::create_dir(folder.path("2020-03-03.csv")).unwrap();
        folder.started();
        assert!(!folder.path("2026-11-28.csv").exists());
        assert!(folder.path("2026-11-29.csv").exists());
        // The next day one more is too old.
        folder.clock.set("2026-12-30 00:01:00");
        folder.add("2026-12-30", "one");
        let mut left: Vec<&str> = others.into();
        left.extend(["2020-03-03.csv", "2026-12-28.csv", "2026-12-30.csv"]);
        left.sort();
        assert_eq!(folder.names(), left);
    }

    #[test]
    fn nothing_goes_while_no_other_record_is_recent() {
        let mut folder = Folder::made();
        folder.put("2026-11-01.csv", HEADER);
        folder.put("2026-11-02.csv", HEADER);
        folder.started();
        folder.add(DAY, "one");
        // Today's file is the one that is begun, not another.
        folder.started();
        assert!(folder.path("2026-11-01.csv").exists());
        assert!(folder.path("2026-11-02.csv").exists());
        // The next day there is one of yesterday.
        folder.clock.set("2026-12-30 00:01:00");
        folder.add("2026-12-30", "two");
        assert_eq!(folder.names(), [FILE, "2026-12-30.csv"]);
    }

    fn usage() -> Usage {
        Usage {
            cpu: 1.0,
            memory_mb: 2,
            net: None,
        }
    }

    /// Whether the thread of this record ends, as it does once a server has
    /// stopped.
    fn settles(record: &Record) -> bool {
        record
            .queue()
            .wait_ended(Instant::now() + Duration::from_secs(10))
    }

    /// A server that is started in `dir`, read once and stopped.
    fn run(record: &mut Record, dir: &Path) {
        record.start(dir);
        record.read(usage(), secs(1.0), NetRead::Unknown, Some(3));
        record.end();
        assert!(settles(record), "a thread stays");
    }

    const LINE: &str = "2026-12-29 18:40:00,1.0,1.0,2,2,,,3\r\n";

    #[test]
    fn a_record_of_the_future_makes_none_recent() {
        let mut folder = Folder::made();
        folder.put("2026-11-01.csv", HEADER);
        folder.put("2027-05-05.csv", HEADER);
        folder.started();
        folder.add(DAY, "one");
        assert!(folder.path("2026-11-01.csv").exists());
    }

    #[test]
    fn only_what_is_too_old_by_the_day_begun_and_by_today_goes() {
        let mut folder = Folder::made();
        folder.put("2026-11-29.csv", HEADER);
        folder.put("2026-11-30.csv", HEADER);
        folder.put("2026-12-29.csv", HEADER);
        // A line that waited is written when the clock is far ahead.
        folder.clock.set("2027-06-01 00:00:00");
        folder.add("2026-12-30", "one");
        assert!(!folder.path("2026-11-29.csv").exists());
        assert!(folder.path("2026-11-30.csv").exists());
        assert!(folder.path("2026-12-29.csv").exists());
    }

    #[test]
    fn what_waits_is_given_up_once_the_last_try_of_a_stopped_server_is_over() {
        let folder = Folder::made();
        let (open, opened) = mpsc::channel::<()>();
        let opened = Mutex::new(opened);
        let put = move |file: &mut File, bytes: &[u8]| {
            let _ = opened.lock().unwrap().recv();
            file.write_all(bytes)
        };
        let mut record = Record::with(folder.clock.clone(), Box::new(put));
        record.start(&folder.server());
        record.read(usage(), secs(1.0), NetRead::Unknown, Some(3));
        record.end();
        let lets_go = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(open);
        });
        record
            .queue()
            .give_up(Instant::now() + Duration::from_secs(10));
        assert_eq!(folder.file(FILE), format!("{HEADER}{LINE}"));
        lets_go.join().unwrap();
        // What could not be written goes.
        fs::remove_dir_all(folder.server().join("performance")).unwrap();
        fs::write(folder.server().join("performance"), "").unwrap();
        run(&mut record, &folder.server());
        assert_eq!(record.queue().waits(), 1);
        record
            .queue()
            .give_up(Instant::now() + Duration::from_secs(10));
        assert_eq!(record.queue().waits(), 0);
    }

    #[test]
    fn a_line_that_a_drive_holds_is_told_to_who_waits_for_it() {
        let folder = Folder::made();
        let (open, opened) = mpsc::channel::<()>();
        let (begins, begun) = mpsc::channel::<()>();
        let opened = Mutex::new(opened);
        let put = move |file: &mut File, bytes: &[u8]| {
            let _ = begins.send(());
            let _ = opened.lock().unwrap().recv();
            file.write_all(bytes)
        };
        let mut record = Record::with(folder.clock.clone(), Box::new(put));
        record.start(&folder.server());
        record.read(usage(), secs(1.0), NetRead::Unknown, Some(3));
        record.end();
        begun.recv().unwrap();
        let held = record.queue().held_after(Instant::now());
        assert_eq!(held, Some(format!("performance/{FILE}")));
        drop(open);
        let held = record.queue().held_after(Instant::now() + MINUTE);
        assert_eq!(held, None);
        assert_eq!(folder.file(FILE), format!("{HEADER}{LINE}"));
    }

    #[test]
    fn a_line_whose_server_was_let_go_is_not_written_any_more() {
        let folder = Folder::made();
        let record = Record::with_clock(folder.clock.clone());
        let queue = record.queue();
        let line = |minute: &str| Row {
            day: FILE.trim_end_matches(".csv").to_string(),
            line: minute.to_string(),
        };
        let mut waiting = queue.lock();
        waiting.add(line("first"));
        waiting.add(line("second"));
        let (number, row) = waiting.lines[0].clone();
        drop(waiting);
        queue.put_row(&folder.server(), &row, number).unwrap();
        assert_eq!(folder.file(FILE), format!("{HEADER}first\r\n"));
        // The drive answers only once the server is gone.
        let (number, row) = queue.lock().lines[1].clone();
        queue.give_up(Instant::now());
        queue.put_row(&folder.server(), &row, number).unwrap();
        assert_eq!(folder.file(FILE), format!("{HEADER}first\r\n"));
    }

    #[test]
    fn whether_a_line_is_wanted_is_asked_right_before_each_open() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(FILE);
        let put: &Put = &|file, bytes| file.write_all(bytes);
        for (is_there, asks) in [(false, 1), (true, 1), (true, 2)] {
            if is_there {
                fs::write(&path, "another's").unwrap();
            }
            let left = std::cell::Cell::new(asks);
            // It is let go between two of the looks.
            let is_wanted = || {
                left.set(left.get() - 1);
                left.get() > 0
            };
            assert!(!append(&path, "line", put, &is_wanted).unwrap());
            assert_eq!(left.get(), 0);
            match is_there {
                true => assert_eq!(fs::read_to_string(&path).unwrap(), "another's"),
                false => assert!(!path.exists()),
            }
        }
    }

    #[test]
    fn nothing_of_a_running_server_is_given_up() {
        let folder = Folder::made();
        let mut record = Record::with_clock(folder.clock.clone());
        fs::write(folder.server().join("performance"), "").unwrap();
        record.start(&folder.server());
        folder.clock.set("2026-12-29 18:42:00");
        record.read(usage(), MINUTE, NetRead::Unknown, None);
        let asked = Instant::now();
        record
            .queue()
            .give_up(Instant::now() + Duration::from_secs(10));
        assert!(asked.elapsed() < Duration::from_secs(5));
        assert_eq!(record.queue().waits(), 1);
    }

    #[test]
    fn a_record_is_written_on_a_thread_that_ends_with_the_run() {
        let folder = Folder::made();
        let mut record = Record::with_clock(folder.clock.clone());
        record.start(&folder.server());
        record.read(usage(), secs(1.0), NetRead::Unknown, Some(3));
        record.end();
        // Nothing runs.
        record.read(usage(), secs(1.0), NetRead::Unknown, Some(3));
        assert!(settles(&record), "a thread stays");
        assert_eq!(folder.file(FILE), format!("{HEADER}{LINE}"));
    }

    #[test]
    fn what_could_not_be_written_goes_with_the_next_start_in_the_same_folder() {
        let folder = Folder::made();
        let mut record = Record::with_clock(folder.clock.clone());
        let in_the_way = folder.server().join("performance");
        fs::write(&in_the_way, "").unwrap();
        run(&mut record, &folder.server());
        assert_eq!(record.queue().waits(), 1);
        fs::remove_file(&in_the_way).unwrap();
        run(&mut record, &folder.server());
        assert_eq!(folder.file(FILE), format!("{HEADER}{LINE}{LINE}"));
    }

    #[test]
    fn what_waited_for_another_folder_is_given_up() {
        let folder = Folder::made();
        let other = folder.dir.path().join("other");
        fs::create_dir(&other).unwrap();
        let mut record = Record::with_clock(folder.clock.clone());
        fs::write(folder.server().join("performance"), "").unwrap();
        run(&mut record, &folder.server());
        run(&mut record, &other);
        assert_eq!(record.queue().waits(), 0);
        assert_eq!(
            fs::read_to_string(other.join("performance").join(FILE)).unwrap(),
            format!("{HEADER}{LINE}")
        );
    }

    #[test]
    fn what_waits_can_be_given_up() {
        let folder = Folder::made();
        let mut record = Record::with_clock(folder.clock.clone());
        fs::write(folder.server().join("performance"), "").unwrap();
        run(&mut record, &folder.server());
        record.queue().forget();
        assert_eq!(record.queue().waits(), 0);
    }

    #[test]
    fn a_drive_that_hangs_holds_up_no_meter_and_no_more_than_a_day_waits() {
        let folder = Folder::made();
        let (open, opened) = mpsc::channel::<()>();
        let opened = Mutex::new(opened);
        let put = move |file: &mut File, bytes: &[u8]| {
            // Until the test lets go of the sender.
            let _ = opened.lock().unwrap().recv();
            file.write_all(bytes)
        };
        let mut record = Record::with(folder.clock.clone(), Box::new(put));
        record.start(&folder.server());
        // A line with each reading: more than two days of them.
        for minute in 0..3000 {
            folder.clock.set("2026-12-29 00:00:00");
            let now = time("2026-12-29 00:00:00") + MINUTE * (minute + 1);
            *folder.clock.0.lock().unwrap() = now;
            record.read(usage(), MINUTE, NetRead::Unknown, None);
        }
        assert!(record.queue().waits() <= MOST_WAITING);
        drop(open);
        record.end();
        // A file is opened for each line of the day, which takes a while on a PC
        // that is busy.
        let until = Instant::now() + Duration::from_secs(120);
        assert!(record.queue().wait_ended(until), "a thread stays");
    }

    #[test]
    fn a_write_that_fails_in_the_middle_leaves_the_file_as_it_was() {
        let mut folder = Folder::made();
        folder.add(DAY, "one");
        let failing = Arc::new(AtomicBool::new(true));
        let fails = failing.clone();
        folder.queue.put = Box::new(move |file, bytes| {
            if fails.load(Ordering::SeqCst) {
                // As a full disk: a part gets there.
                file.write_all(&bytes[..bytes.len() / 2])?;
                return Err(ErrorKind::StorageFull.into());
            }
            file.write_all(bytes)
        });
        folder.add(DAY, "two and more");
        assert_eq!(folder.file(FILE), format!("{HEADER}one\r\n"));
        // A file that this very try made and could not begin is gone again.
        folder.add("2026-12-30", "three");
        assert!(!folder.path("2026-12-30.csv").exists());
        failing.store(false, Ordering::SeqCst);
        folder.queue.pass();
        assert_eq!(
            folder.file(FILE),
            format!("{HEADER}one\r\ntwo and more\r\n")
        );
        assert_eq!(folder.file("2026-12-30.csv"), format!("{HEADER}three\r\n"));
    }

    #[test]
    fn only_dated_files_in_that_folder_are_of_the_record() {
        let folder = Folder::made();
        let records = ["performance/2026-12-29.csv", "performance/2024-02-29.csv"];
        let others = [
            "performance",
            "performance/config.yml",
            "performance/2026-02-29.csv",
            "performance/old/2026-12-29.csv",
            "plugins/performance/2026-12-29.csv",
            "2026-12-29.csv",
        ];
        for at in records
            .iter()
            .chain(&others)
            .filter(|at| **at != "performance")
        {
            let file = folder.server().join(at);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, HEADER).unwrap();
        }
        for at in records {
            assert!(is_record(&folder.server(), at), "{at}");
        }
        for at in others {
            assert!(!is_record(&folder.server(), at), "{at}");
        }
        // A folder of such a name is none.
        fs::create_dir(folder.path("2026-12-27.csv")).unwrap();
        assert!(!is_record(&folder.server(), "performance/2026-12-27.csv"));
        fs::remove_file(folder.path("2024-02-29.csv")).unwrap();
        fs::remove_file(folder.path("2026-02-29.csv")).unwrap();
        folder.put("2026-12-26.csv", "of a plugin");
        assert_eq!(there(&folder.server()), ["performance/2026-12-29.csv"]);
    }
}
