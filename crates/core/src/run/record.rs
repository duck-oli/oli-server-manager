//! The record of what a server uses, which it has in its own folder for other
//! programs to show: `performance\<day>.csv`, a line a minute while it runs.

use std::collections::{HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::meter::spawn;
use crate::metrics::{NetRead, Usage};
use crate::schedule::{Clock, Local, WindowsClock};

/// The folder of the record, in a server's.
const FOLDER: &str = "performance";
/// The first line of a file, with the mark by which Excel knows its letters.
const HEADER: &str = "\u{FEFF}시각,CPU 평균(%),CPU 최고(%),메모리 평균(MB),메모리 최고(MB),보내기(KB/s),받기(KB/s),접속자\r\n";
/// Begins the header, without the mark: by it a file is known to be a record.
const TITLE: &str = "시각,CPU 평균(%),";
/// The days before today whose files stay.
const KEPT_DAYS: i64 = 30;
/// The most lines that wait to be written: those of a day.
const MOST_WAITING: usize = 24 * 60;
/// How long a line that waits is tried again, if no new one comes before.
const AGAIN: Duration = Duration::from_secs(60);
const MINUTE: Duration = Duration::from_secs(60);
const DAY: i64 = 24 * 60 * 60;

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
        players: u32,
    ) -> Vec<Row> {
        let at = at.duration_since(UNIX_EPOCH).unwrap_or_default();
        let mut from = at.saturating_sub(over);
        // The two clocks do not go quite alike: what was counted is not counted
        // again. After a clock was set back further, it is.
        if let Some(last) = self.last.filter(|last| *last <= at) {
            from = from.max(last);
        }
        self.last = Some(at);
        for (number, share) in minutes_of(from, at) {
            let minute = self.minute(number);
            minute.cpu.take(usage.cpu.into(), share);
            minute.memory.take(usage.memory_mb.into(), share);
            minute.players.take(players.into(), share);
        }
        match net {
            NetRead::New(net, over) => {
                // Also of the readings that waited for it.
                for (number, share) in minutes_of(at.saturating_sub(over), at) {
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

/// Whether a file that begins so has nothing in it but perhaps a part of the
/// header.
fn is_unbegun(head: &[u8]) -> bool {
    head.len() < HEADER.len() && HEADER.as_bytes().starts_with(head)
}

/// Whether a file that begins so is a record, and not another's of that name.
fn is_ours(head: &[u8]) -> bool {
    let marked = "\u{FEFF}".as_bytes();
    is_unbegun(head)
        || head
            .strip_prefix(marked)
            .unwrap_or(head)
            .starts_with(TITLE.as_bytes())
}

/// Appends the line to the file at `path`, which is open for no longer than
/// that. Tells whether the file was begun by it.
fn append(path: &Path, line: &str) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(found) if !found.is_file() => return Err(ErrorKind::InvalidInput.into()),
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    let head = head(&mut file)?;
    if !is_ours(&head) {
        return Err(ErrorKind::AlreadyExists.into());
    }
    let begins = is_unbegun(&head);
    let mut text = String::new();
    if begins {
        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;
        text.push_str(HEADER);
    } else {
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0];
        file.read_exact(&mut last)?;
        // The line before is torn.
        if last != *b"\n" {
            text.push_str("\r\n");
        }
    }
    text.push_str(line);
    text.push_str("\r\n");
    file.write_all(text.as_bytes())?;
    Ok(begins)
}

/// Removes the records in `dir` that are older than they are kept.
fn prune(dir: &Path, clock: &dyn Clock) {
    let today = clock.local(clock.now()).since_epoch().unwrap_or_default();
    let today = today.div_euclid(DAY);
    let Ok(entries) = folder_in(dir).and_then(fs::read_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let day = entry.file_name().to_str().and_then(day_of);
        let is_old = day.is_some_and(|day| today - day > KEPT_DAYS);
        let is_file = entry.file_type().is_ok_and(|kind| kind.is_file());
        if !is_old || !is_file {
            continue;
        }
        let head = File::open(entry.path()).and_then(|mut file| head(&mut file));
        if head.is_ok_and(|head| is_ours(&head)) {
            // One that is held goes another day.
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Puts lines into the files.
struct Writer {
    clock: Arc<dyn Clock>,
    /// The oldest first, each with the server folder it is for.
    waiting: VecDeque<(PathBuf, Row)>,
    /// Whether the log has been told that they wait.
    told: bool,
}

impl Writer {
    fn new(clock: Arc<dyn Clock>) -> Writer {
        Writer {
            clock,
            waiting: VecDeque::new(),
            told: false,
        }
    }

    /// A server has been started in `dir`.
    fn started(&mut self, dir: &Path) {
        prune(dir, &*self.clock);
    }

    fn add(&mut self, dir: &Path, row: Row) {
        if self.waiting.len() == MOST_WAITING {
            self.waiting.pop_front();
        }
        self.waiting.push_back((dir.to_path_buf(), row));
    }

    /// Writes what waits. What cannot be written goes on waiting, and what comes
    /// after it in the same file with it.
    fn write(&mut self) {
        let mut held = HashSet::new();
        let mut failed = None;
        for (dir, row) in std::mem::take(&mut self.waiting) {
            let file = (dir, row.day.clone());
            if !held.contains(&file) {
                match self.put(&file.0, &row) {
                    Ok(()) => continue,
                    Err(error) => {
                        failed = Some(error.kind());
                        held.insert(file.clone());
                    }
                }
            }
            self.waiting.push_back((file.0, row));
        }
        if let Some(kind) = failed
            && !self.told
        {
            tracing::warn!(%kind, "cannot write the record of the performance yet");
        }
        self.told = !self.waiting.is_empty();
    }

    fn put(&self, dir: &Path, row: &Row) -> io::Result<()> {
        // Never the server folder itself: one that is gone stays gone.
        match fs::create_dir(dir.join(FOLDER)) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error),
            _ => {}
        }
        let path = folder_in(dir)?.join(format!("{}.csv", row.day));
        if append(&path, &row.line)? {
            prune(dir, &*self.clock);
        }
        Ok(())
    }
}

/// What the thread that writes is told.
enum Told {
    Started(PathBuf),
    Row(PathBuf, Row),
}

/// The thread of its own, until the last who could tell it something is gone.
fn keep_writing(clock: Arc<dyn Clock>, told: &mpsc::Receiver<Told>) {
    let mut writer = Writer::new(clock);
    loop {
        let next = if writer.waiting.is_empty() {
            told.recv().map_err(mpsc::RecvTimeoutError::from)
        } else {
            told.recv_timeout(AGAIN)
        };
        match next {
            Ok(Told::Started(dir)) => writer.started(&dir),
            Ok(Told::Row(dir, row)) => {
                writer.add(&dir, row);
                writer.write();
            }
            Err(mpsc::RecvTimeoutError::Timeout) => writer.write(),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                writer.write();
                return;
            }
        }
    }
}

/// The record of a server, as its meter keeps it. Nothing here touches a drive:
/// its thread does.
pub(super) struct Record {
    clock: Arc<dyn Clock>,
    minutes: Minutes,
    /// The folder of the run there is.
    dir: Option<PathBuf>,
    /// What tells the thread, and what ends once the thread has.
    writer: Option<(mpsc::Sender<Told>, mpsc::Receiver<()>)>,
}

impl Default for Record {
    fn default() -> Record {
        Record::with_clock(Arc::new(WindowsClock))
    }
}

impl Record {
    fn with_clock(clock: Arc<dyn Clock>) -> Record {
        Record {
            clock,
            minutes: Minutes::default(),
            dir: None,
            writer: None,
        }
    }

    /// A server has been started in `dir`.
    pub(super) fn start(&mut self, dir: &Path) {
        self.end();
        self.dir = Some(dir.to_path_buf());
        self.tell(Told::Started(dir.to_path_buf()));
    }

    /// What was read of it now, of the time `over` before.
    pub(super) fn read(&mut self, usage: Usage, over: Duration, net: NetRead, players: u32) {
        if self.dir.is_none() {
            return;
        }
        let now = self.clock.now();
        let rows = self
            .minutes
            .take(&*self.clock, now, usage, over, net, players);
        self.send(rows);
    }

    /// It runs no more.
    pub(super) fn end(&mut self) {
        let rows = self.minutes.end(&*self.clock);
        self.send(rows);
        self.dir = None;
    }

    /// Ends the run and the thread. What is given fails to receive once the
    /// thread has written what it could.
    pub(super) fn close(&mut self) -> Option<mpsc::Receiver<()>> {
        self.end();
        self.writer.take().map(|(_, done)| done)
    }

    fn send(&mut self, rows: Vec<Row>) {
        let Some(dir) = self.dir.clone() else {
            return;
        };
        for row in rows {
            self.tell(Told::Row(dir.clone(), row));
        }
    }

    fn tell(&mut self, told: Told) {
        if self.writer.is_none() {
            let (tell, heard) = mpsc::channel();
            let (ends, done) = mpsc::channel::<()>();
            let clock = self.clock.clone();
            let work = move || {
                keep_writing(clock, &heard);
                drop(ends);
            };
            if spawn("write the record of a server".to_string(), work) {
                self.writer = Some((tell, done));
            }
        }
        if let Some((tell, _)) = &self.writer {
            // It ends only once this is gone.
            let _ = tell.send(told);
        }
    }
}

/// Whether the place `at`, below a server folder with `/` in it, is a file of the
/// record.
pub(crate) fn is_record(at: &str) -> bool {
    at.split_once('/')
        .is_some_and(|(folder, name)| folder.eq_ignore_ascii_case(FOLDER) && day_of(name).is_some())
}

/// The files of the record in the server folder `root`, spelled as they are.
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
            if day_of(of).is_some() && file.file_type().is_ok_and(|kind| kind.is_file()) {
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

    fn net(up: u64, down: u64, over: f64) -> NetRead {
        NetRead::New(Net { up, down }, secs(over))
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
            net(10240, 2048, 0.5),
            1,
        );
        read.take("2026-12-29 18:40:05", 4.5, 10.0, 2000, net(0, 0, 4.5), 1);
        read.take(
            "2026-12-29 18:40:10",
            5.0,
            0.0,
            1000,
            net(1024, 1024, 5.0),
            3,
        );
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
        read.take("2026-12-29 18:40:20", 10.0, 1.0, 1, net(2048, 0, 10.0), 0);
        read.end();
        // A 0 that was read is one.
        assert_eq!(read.lines, ["2026-12-29 18:40:00,1.0,1.0,1,1,2.0,0.0,0"]);
    }

    #[test]
    fn a_minute_waits_for_what_the_network_tells_of_it_later() {
        let mut read = Read::new();
        read.take("2026-12-29 18:40:50", 1.0, 1.0, 1, net(0, 0, 1.0), 0);
        read.take("2026-12-29 18:41:01", 11.0, 1.0, 1, NetRead::Awaited, 0);
        assert!(read.lines.is_empty(), "{:?}", read.lines);
        // Of the 12 s since the last report.
        read.take(
            "2026-12-29 18:41:02",
            1.0,
            1.0,
            1,
            net(12288, 1024, 12.0),
            0,
        );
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

    /// A server folder and a writer for it.
    struct Folder {
        dir: tempfile::TempDir,
        clock: Arc<Wall>,
        writer: Writer,
    }

    impl Folder {
        fn new() -> Folder {
            let clock = Wall::at("2026-12-29 18:41:00");
            Folder {
                dir: tempfile::tempdir().unwrap(),
                writer: Writer::new(clock.clone()),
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
            self.writer.add(&dir, row);
            self.writer.write();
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
        folder.writer.write();
        assert_eq!(
            folder.file(FILE),
            format!("{HEADER}one\r\ntwo\r\nthree\r\n")
        );
        folder.writer.write();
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
        folder.writer.write();
        assert_eq!(folder.file(FILE), format!("{HEADER}one\r\n"));
    }

    #[test]
    fn no_more_than_a_day_of_lines_waits() {
        let mut folder = Folder::new();
        for number in 0..24 * 60 + 2 {
            folder.add(DAY, &number.to_string());
        }
        fs::create_dir(folder.server()).unwrap();
        folder.writer.write();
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
        // Of a header that is torn nothing is left.
        folder.put("2026-12-30.csv", &HEADER[..9]);
        folder.add("2026-12-30", "three");
        assert_eq!(folder.file("2026-12-30.csv"), format!("{HEADER}three\r\n"));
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
        folder.writer.started(&folder.server());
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
        folder.writer.started(&folder.server());
        folder.add(DAY, "one");
        assert_eq!(fs::read_to_string(&file).unwrap(), "of a plugin");
    }

    #[test]
    fn what_others_have_in_the_folder_is_neither_changed_nor_deleted() {
        let mut folder = Folder::made();
        folder.put("config.yml", "a: 1");
        folder.put(FILE, "a plugin's, named like a day");
        folder.put("2020-01-01.csv", "and an old one of it");
        folder.writer.started(&folder.server());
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
        fs::create_dir(folder.path("2020-03-03.csv")).unwrap();
        folder.writer.started(&folder.server());
        assert!(!folder.path("2026-11-28.csv").exists());
        assert!(folder.path("2026-11-29.csv").exists());
        // The next day one more is too old.
        folder.clock.set("2026-12-30 00:01:00");
        folder.add("2026-12-30", "one");
        let mut left: Vec<&str> = others.into();
        left.extend(["2020-03-03.csv", "2026-12-30.csv"]);
        left.sort();
        assert_eq!(folder.names(), left);
    }

    #[test]
    fn a_record_is_written_on_a_thread_of_its_own() {
        let folder = Folder::made();
        let mut record = Record::with_clock(folder.clock.clone());
        record.start(&folder.server());
        let usage = Usage {
            cpu: 1.0,
            memory_mb: 2,
            net: None,
        };
        record.read(usage, secs(1.0), NetRead::Unknown, 3);
        record.end();
        // Nothing runs.
        record.read(usage, secs(1.0), NetRead::Unknown, 3);
        let done = record.close().expect("it has a thread");
        assert_eq!(
            done.recv_timeout(secs(30.0)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
        assert_eq!(
            folder.file(FILE),
            format!("{HEADER}2026-12-29 18:40:00,1.0,1.0,2,2,,,3\r\n")
        );
    }

    #[test]
    fn only_dated_files_in_that_folder_are_of_the_record() {
        for at in ["performance/2026-12-29.csv", "Performance/2024-02-29.csv"] {
            assert!(is_record(at), "{at}");
        }
        for at in [
            "performance",
            "performance/config.yml",
            "performance/2026-02-29.csv",
            "performance/old/2026-12-29.csv",
            "plugins/performance/2026-12-29.csv",
            "2026-12-29.csv",
        ] {
            assert!(!is_record(at), "{at}");
        }
        let folder = Folder::made();
        folder.put(FILE, "");
        folder.put("config.yml", "");
        assert_eq!(there(&folder.server()), ["performance/2026-12-29.csv"]);
    }
}
