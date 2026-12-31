//! The app's log: `app.log` holds today, and the days before are kept as
//! `app-YYYY-MM-DD.log` for two weeks.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        mpsc::{self, SyncSender, TrySendError},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use tracing_subscriber::fmt::MakeWriter;
use windows_sys::Win32::{
    Foundation::SYSTEMTIME,
    System::SystemInformation::{GetLocalTime, GetSystemTime},
};

const NAME: &str = "app.log";
const KEPT: usize = 14;
const DAY: i64 = 24 * 60 * 60;

/// The days since 1970 of a date.
fn day_of(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year - era * 400;
    let month = (month + 9) % 12;
    let of_year = (153 * month + 2) / 5 + day - 1;
    let in_era = of_era * 365 + of_era / 4 - of_era / 100 + of_year;
    era * 146_097 + in_era - 719_468
}

/// The date of a number of days since 1970, as "2026-12-27".
fn date(days: i64) -> String {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let in_era = days - era * 146_097;
    let of_era = (in_era - in_era / 1460 + in_era / 36_524 - in_era / 146_096) / 365;
    let of_year = in_era - (365 * of_era + of_era / 4 - of_era / 100);
    let month = (5 * of_year + 2) / 153;
    let day = of_year - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// How far the PC's clock is ahead of the world's, in seconds.
fn ahead() -> i64 {
    let seconds = |t: SYSTEMTIME| {
        day_of(t.wYear.into(), t.wMonth.into(), t.wDay.into()) * DAY
            + i64::from(t.wHour) * 3600
            + i64::from(t.wMinute) * 60
    };
    // SAFETY: both fill a structure that may be zero before.
    let (mut here, mut there): (SYSTEMTIME, SYSTEMTIME) =
        unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
    // SAFETY: the structures outlive the calls.
    unsafe {
        GetLocalTime(&mut here);
        GetSystemTime(&mut there);
    }
    seconds(here) - seconds(there)
}

/// The day of the PC's calendar a moment falls on.
fn local_day(at: SystemTime) -> i64 {
    let seconds = at.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
    (seconds + ahead()).div_euclid(DAY)
}

struct Open {
    day: i64,
    file: File,
}

/// The files, which only the writing thread touches.
struct Files {
    dir: PathBuf,
    open: Option<Open>,
}

impl Files {
    fn write_on(&mut self, day: i64, text: &[u8]) -> io::Result<()> {
        if self.open.as_ref().is_none_or(|open| open.day != day) {
            self.open = None;
            self.open = Some(Open {
                day,
                file: begin(&self.dir, day)?,
            });
        }
        let open = self.open.as_mut().expect("opened just now");
        open.file.write_all(text)
    }
}

/// How many lines wait for the disk at most.
const WAITING: usize = 1024;

enum Message {
    Line(Vec<u8>),
    /// Answered once all before it is written.
    Flush(mpsc::Sender<()>),
}

/// The log of the app. Lines go to a thread of their own, which writes and
/// rotates: a disk that is full or slow costs lines, and never holds up whoever
/// logs, such as the screen.
pub struct LogFile {
    lines: SyncSender<Message>,
    /// Until when the end of the app waits for the disk, once it began.
    end: OnceLock<Instant>,
}

impl LogFile {
    pub fn new(dir: PathBuf) -> LogFile {
        let mut files = Files { dir, open: None };
        LogFile::with_writer(move |text| files.write_on(local_day(SystemTime::now()), text))
    }

    fn with_writer(mut write: impl FnMut(&[u8]) -> io::Result<()> + Send + 'static) -> LogFile {
        let (lines, waiting) = mpsc::sync_channel(WAITING);
        // Without the thread lines are lost, which is all that costs.
        let _ = std::thread::Builder::new()
            .name("log".to_string())
            .spawn(move || {
                for message in waiting {
                    match message {
                        Message::Line(text) => {
                            let _ = write(&text);
                        }
                        Message::Flush(done) => {
                            let _ = done.send(());
                        }
                    }
                }
            });
        LogFile {
            lines,
            end: OnceLock::new(),
        }
    }

    /// Like [`LogFile::flush_within`] for the end of the app, whose handlers
    /// ask one after another: together they wait `limit`, once.
    pub fn flush_at_end(&self, limit: Duration) -> bool {
        let until = *self.end.get_or_init(|| Instant::now() + limit);
        self.flush_within(until.saturating_duration_since(Instant::now()))
    }

    /// Writes what waits, waiting for that at most `limit`. `false` if it was
    /// not all written.
    pub fn flush_within(&self, limit: Duration) -> bool {
        let until = Instant::now() + limit;
        let (done, written) = mpsc::channel();
        let mut message = Message::Flush(done);
        loop {
            match self.lines.try_send(message) {
                Ok(()) => break,
                Err(TrySendError::Full(back)) if Instant::now() < until => {
                    message = back;
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => return false,
            }
        }
        written
            .recv_timeout(until.saturating_duration_since(Instant::now()))
            .is_ok()
    }
}

/// Opens the file of `day`, after putting an older one aside.
fn begin(dir: &Path, day: i64) -> io::Result<File> {
    fs::create_dir_all(dir)?;
    let current = dir.join(NAME);
    if let Ok(written) = fs::metadata(&current).and_then(|found| found.modified()) {
        let before = local_day(written);
        if before < day {
            let aside = dir.join(format!("app-{}.log", date(before)));
            // It stays in `app.log` if it cannot be moved.
            let _ = fs::rename(&current, aside);
            forget_old(dir);
        }
    }
    OpenOptions::new().create(true).append(true).open(current)
}

/// Whether this is a name `begin` puts a day aside under, and no other file
/// that only looks like one.
fn is_dated(name: &str) -> bool {
    let Some(text) = name
        .strip_prefix("app-")
        .and_then(|rest| rest.strip_suffix(".log"))
    else {
        return false;
    };
    let part = |range: Range<usize>| text.get(range)?.parse::<i64>().ok();
    let (Some(year), Some(month), Some(day)) = (part(0..4), part(5..7), part(8..10)) else {
        return false;
    };
    // Only a day that exists is written back as it was read.
    date(day_of(year, month, day)) == text
}

fn forget_old(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut old: Vec<PathBuf> = entries
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_dated)
        })
        .collect();
    // The dates sort as they read.
    old.sort();
    let many = old.len().saturating_sub(KEPT);
    for path in old.into_iter().take(many) {
        let _ = fs::remove_file(path);
    }
}

impl Write for &LogFile {
    fn write(&mut self, text: &[u8]) -> io::Result<usize> {
        // Lost if too much waits already.
        let _ = self.lines.try_send(Message::Line(text.to_vec()));
        Ok(text.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for LogFile {
    type Writer = &'a LogFile;

    fn make_writer(&'a self) -> &'a LogFile {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn days_read_as_dates() {
        for (days, text) in [
            (0, "1970-01-01"),
            (day_of(2026, 12, 27), "2026-12-27"),
            (day_of(2028, 2, 29), "2028-02-29"),
            (day_of(2027, 1, 1) - 1, "2026-12-31"),
        ] {
            assert_eq!(date(days), text);
        }
        assert_eq!(day_of(2000, 3, 1), 11_017);
    }

    #[test]
    fn a_disk_that_hangs_costs_lines_and_never_the_caller() {
        let (free, freed) = mpsc::channel::<()>();
        let written = Arc::new(Mutex::new(0));
        let count = written.clone();
        let log = Arc::new(LogFile::with_writer(move |_| {
            // Until the test lets go.
            let _ = freed.recv();
            *count.lock().unwrap() += 1;
            Ok(())
        }));
        let caller = log.clone();
        let (done, finished) = mpsc::channel();
        std::thread::spawn(move || {
            for _ in 0..10_000 {
                (&*caller).write_all(b"a line\n").unwrap();
            }
            done.send(()).unwrap();
        });
        finished
            .recv_timeout(Duration::from_secs(5))
            .expect("the caller was held up");
        assert!(!log.flush_within(Duration::from_millis(100)));

        drop(free);
        assert!(log.flush_within(Duration::from_secs(5)));
        let written = *written.lock().unwrap();
        assert!(written > 0 && written < 10_000, "{written}");
    }

    #[test]
    fn the_end_of_the_app_waits_for_the_log_only_once() {
        let (free, freed) = mpsc::channel::<()>();
        let log = LogFile::with_writer(move |_| {
            let _ = freed.recv();
            Ok(())
        });
        (&log).write_all(b"a line\n").unwrap();
        // Each handler of the end asks.
        let started = Instant::now();
        for _ in 0..3 {
            assert!(!log.flush_at_end(Duration::from_millis(300)));
        }
        let took = started.elapsed();
        assert!(took < Duration::from_millis(600), "{took:?}");
        drop(free);
    }

    #[test]
    fn what_waits_is_written_when_the_app_ends() {
        let temp = tempfile::tempdir().unwrap();
        let log = LogFile::new(temp.path().to_path_buf());
        (&log).write_all(b"the last line\n").unwrap();
        assert!(log.flush_within(Duration::from_secs(5)));
        let text = fs::read_to_string(temp.path().join(NAME)).unwrap();
        assert_eq!(text, "the last line\n");
    }

    #[test]
    fn each_day_has_its_file_and_only_two_weeks_stay() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("logs");
        let now = SystemTime::now();
        let today = local_day(now);
        let mut log = Files {
            dir: dir.clone(),
            open: None,
        };
        log.write_on(today, b"one\n").unwrap();
        log.write_on(today, b"two\n").unwrap();
        // Also if the day went over just now.
        let written = OpenOptions::new().append(true).open(dir.join(NAME));
        written.unwrap().set_modified(now).unwrap();
        // The next day: what was written today is put aside.
        log.write_on(today + 1, b"three\n").unwrap();
        let aside = dir.join(format!("app-{}.log", date(today)));
        assert_eq!(fs::read_to_string(aside).unwrap(), "one\ntwo\n");
        assert_eq!(fs::read_to_string(dir.join(NAME)).unwrap(), "three\n");

        for n in 0..20 {
            fs::write(dir.join(format!("app-2000-01-{:02}.log", n + 1)), "old").unwrap();
        }
        // Files of someone else's, which only look alike.
        let others = [
            "app-notes.log",
            "app-2000-01-01-copy.log",
            "app-0.log",
            // No such days.
            "app-1999-02-30.log",
            "app-1999-13-01.log",
            "app-1999-02-29.log",
            "app-1999-00-00.log",
        ];
        for other in others {
            fs::write(dir.join(other), "kept").unwrap();
        }
        forget_old(&dir);
        for other in others {
            assert!(dir.join(other).exists(), "{other}");
            fs::remove_file(dir.join(other)).unwrap();
        }
        let dated = fs::read_dir(&dir)
            .unwrap()
            .filter(|e| {
                let name = e.as_ref().unwrap().file_name();
                name.to_string_lossy().starts_with("app-")
            })
            .count();
        assert_eq!(dated, KEPT);
        assert!(!dir.join("app-2000-01-01.log").exists());
    }
}
