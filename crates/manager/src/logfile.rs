//! The app's log: `app.log` holds today, and the days before are kept as
//! `app-YYYY-MM-DD.log` for two weeks.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::{SystemTime, UNIX_EPOCH},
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

pub struct LogFile {
    dir: PathBuf,
    open: Mutex<Option<Open>>,
}

impl LogFile {
    pub fn new(dir: PathBuf) -> LogFile {
        LogFile {
            dir,
            open: Mutex::default(),
        }
    }

    fn write_on(&self, day: i64, text: &[u8]) -> io::Result<()> {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        if open.as_ref().is_none_or(|open| open.day != day) {
            *open = None;
            *open = Some(Open {
                day,
                file: begin(&self.dir, day)?,
            });
        }
        let open = open.as_mut().expect("opened just now");
        open.file.write_all(text)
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

fn forget_old(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut old: Vec<PathBuf> = entries
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("app-") && name.ends_with(".log"))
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
        self.write_on(local_day(SystemTime::now()), text)?;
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
    fn each_day_has_its_file_and_only_two_weeks_stay() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("logs");
        let today = local_day(SystemTime::now());
        let log = LogFile::new(dir.clone());
        log.write_on(today, b"one\n").unwrap();
        log.write_on(today, b"two\n").unwrap();
        // The next day: what was written today is put aside.
        log.write_on(today + 1, b"three\n").unwrap();
        let aside = dir.join(format!("app-{}.log", date(today)));
        assert_eq!(fs::read_to_string(aside).unwrap(), "one\ntwo\n");
        assert_eq!(fs::read_to_string(dir.join(NAME)).unwrap(), "three\n");

        for n in 0..20 {
            fs::write(dir.join(format!("app-2000-01-{:02}.log", n + 1)), "old").unwrap();
        }
        forget_old(&dir);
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
