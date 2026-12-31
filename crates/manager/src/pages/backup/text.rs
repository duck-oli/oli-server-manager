//! Formatting helpers for backup timestamps, causes, sizes, drive space,
//! and export filenames.

use std::{collections::HashSet, path::Path, time::SystemTime};

use mcsm_core::{
    backup::{BackupInfo, Cause, Tab, Work},
    schedule::{Clock as _, Local, WindowsClock},
};

const MIB: f64 = 1024. * 1024.;
const GIB: f64 = 1024. * MIB;

/// Formats a backup timestamp relative to `now`, matching the backup mockup:
/// "오늘 18:00", "내일 21:00", "어제 23:48", "12월 25일 22:02".
pub(crate) fn format_backup_time(at: SystemTime, now: SystemTime) -> String {
    let at = WindowsClock.local(at);
    let now = WindowsClock.local(now);
    let diff = day_number(&at) - day_number(&now);
    let clock = format!("{:02}:{:02}", at.hour, at.minute);
    match diff {
        0 => format!("오늘 {clock}"),
        1 => format!("내일 {clock}"),
        -1 => format!("어제 {clock}"),
        _ if at.year == now.year => format!("{}월 {}일 {clock}", at.month, at.day),
        _ => format!("{}년 {}월 {}일 {clock}", at.year, at.month, at.day),
    }
}

/// The minutes, as they are written, in which more than one of these was made.
pub(crate) fn shared_minutes(
    made: impl IntoIterator<Item = SystemTime>,
    now: SystemTime,
) -> HashSet<String> {
    let mut seen = HashSet::new();
    let minutes = made.into_iter().map(|at| format_backup_time(at, now));
    minutes
        .filter(|minute| !seen.insert(minute.clone()))
        .collect()
}

/// [`format_backup_time`], to the second where the minute is one of `shared`:
/// two backups of one minute are told apart.
pub(crate) fn format_backup_time_among(
    at: SystemTime,
    now: SystemTime,
    shared: &HashSet<String>,
) -> String {
    let minute = format_backup_time(at, now);
    if !shared.contains(&minute) {
        return minute;
    }
    format!("{minute}:{:02}", WindowsClock.local(at).second)
}

/// Days since 1970-01-01 for a local calendar date.
fn day_number(local: &Local) -> i64 {
    let month = i64::from(local.month);
    let year = i64::from(local.year) - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + i64::from(local.day) - 1;
    let of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + of_year;
    era * 146_097 + of_era - 719_468
}

/// Formats the cause of an automatic backup row.
pub(super) fn format_cause(cause: &Cause) -> String {
    match cause {
        Cause::Every { minutes } if *minutes < 60 => format!("{minutes}분마다"),
        Cause::Every { minutes } => format!("{}시간마다", minutes / 60),
        Cause::Schedule { name } => name.clone(),
        Cause::OnStop => "서버를 끌 때".to_string(),
        Cause::BeforeRestore => "되살리기 직전".to_string(),
        Cause::BeforeCoreChange => "코어 바꾸기 직전".to_string(),
        Cause::BeforeContent => "콘텐츠 바꾸기 직전".to_string(),
        Cause::BeforeWorld => "월드 바꾸기 직전".to_string(),
        Cause::BeforePack => "모드팩 업데이트 직전".to_string(),
        Cause::Manual => "수동 백업".to_string(),
        Cause::Unknown(_) => "백업".to_string(),
    }
}

/// What is said of a backup, in its line and in a question about it: what an
/// automatic one was made for, the note (or restore marker) of a manual one.
pub(super) fn format_note(tab: Tab, info: &BackupInfo) -> String {
    if tab == Tab::Auto {
        return format_cause(&info.cause);
    }
    let note = if !info.note.is_empty() {
        info.note.as_str()
    } else if info.cause == Cause::BeforeRestore {
        "되살리기 직전"
    } else if info.cause == Cause::BeforeCoreChange {
        "코어 바꾸기 직전"
    } else if info.cause == Cause::BeforePack {
        "모드팩 업데이트 직전"
    } else {
        ""
    };
    note.to_string()
}

/// The caption of a manual backup row: its note, and how many files were left
/// out while the server was running.
pub(super) fn format_manual_caption(info: &BackupInfo) -> String {
    let base = format_note(Tab::Manual, info);
    if info.left_out == 0 {
        return base;
    }
    let skipped = format!("파일 {}개 제외", info.left_out);
    if base.is_empty() {
        skipped
    } else {
        format!("{base} · {skipped}")
    }
}

/// Formats a backup or drive size in 1024-based units ("38 MB", "1.6 GB", "312 GB").
pub(crate) fn format_backup_size(bytes: u64) -> String {
    let mb = bytes as f64 / MIB;
    if bytes > 0 && mb < 1. {
        "1 MB 미만".to_string()
    } else if mb.round() < 1024. {
        format!("{mb:.0} MB")
    } else {
        let gb = mb / 1024.;
        if gb < 99.95 {
            format!("{gb:.1} GB")
        } else {
            format!("{gb:.0} GB")
        }
    }
}

/// Formats free space on the backup drive, e.g. "D 드라이브에 312 GB 남음".
pub(super) fn format_free(free: u64, dir: Option<&Path>) -> String {
    let size = format_backup_size(free);
    match dir.and_then(drive_letter) {
        Some(letter) => format!("{letter} 드라이브에 {size} 남음"),
        None => format!("{size} 남음"),
    }
}

fn drive_letter(path: &Path) -> Option<char> {
    let text = path.to_str()?;
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        Some((bytes[0] as char).to_ascii_uppercase())
    } else {
        None
    }
}

/// Formats total backup usage with or without a limit.
/// Returns `(headline, optional (bar_label, fraction))`.
pub(super) fn format_usage(taken: u64, limit: Option<u64>) -> (String, Option<(String, f32)>) {
    let Some(limit) = limit.filter(|limit| *limit > 0) else {
        return (format!("전체 {}", format_backup_size(taken)), None);
    };
    let limit_gb = limit as f64 / GIB;
    let limit_str = if (limit_gb - limit_gb.round()).abs() < 0.05 {
        format!("{limit_gb:.0}")
    } else {
        format!("{limit_gb:.1}")
    };
    let ratio = if taken as f64 >= GIB {
        let taken_gb = taken as f64 / GIB;
        let taken_str = if taken_gb < 99.95 {
            format!("{taken_gb:.1}")
        } else {
            format!("{taken_gb:.0}")
        };
        format!("{taken_str} / {limit_str} GB")
    } else {
        format!("{} / {limit_str} GB", format_backup_size(taken))
    };
    let headline = format!("전체 {ratio}");
    let bar_label = format!("전체 백업 용량 {ratio}");
    let fraction = (taken as f64 / limit as f64) as f32;
    (headline, Some((bar_label, fraction)))
}

/// Default filename for exporting an automatic backup:
/// `<서버 이름> 2026-12-27 19.51.zip`.
pub(super) fn format_export_name(server_name: &str, at: SystemTime) -> String {
    let local = WindowsClock.local(at);
    let safe: String = server_name
        .chars()
        .map(|c| {
            if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let safe = safe.trim().trim_end_matches('.');
    let name = if safe.is_empty() { "server" } else { safe };
    format!(
        "{name} {:04}-{:02}-{:02} {:02}.{:02}.zip",
        local.year, local.month, local.day, local.hour, local.minute
    )
}

/// Short Korean heading for an active backup job.
pub(super) fn work_label(work: Work) -> &'static str {
    match work {
        Work::Auto => "자동 백업",
        Work::Manual => "수동 백업",
        Work::Restore => "되살리기",
        Work::Export => "백업 내보내기",
        Work::Move => "백업 옮기기",
        Work::Core => "코어 바꾸기",
        Work::World => "월드 바꾸기",
        Work::Pack => "모드팩 업데이트",
    }
}

#[cfg(test)]
mod tests {
    use mcsm_core::model::ServerKind;

    use super::*;

    #[test]
    fn sizes_and_usage_match_the_mockup() {
        const M: u64 = 1024 * 1024;
        const G: u64 = 1024 * M;
        assert_eq!(format_backup_size(0), "0 MB");
        assert_eq!(format_backup_size(512), "1 MB 미만");
        assert_eq!(format_backup_size(38 * M), "38 MB");
        assert_eq!(format_backup_size((1.6 * G as f64) as u64), "1.6 GB");
        assert_eq!(format_backup_size(312 * G), "312 GB");

        let (head, bar) = format_usage((6.7 * G as f64) as u64, Some(20 * G));
        assert_eq!(head, "전체 6.7 / 20 GB");
        assert_eq!(bar.as_ref().unwrap().0, "전체 백업 용량 6.7 / 20 GB");

        let (head, bar) = format_usage((6.7 * G as f64) as u64, None);
        assert_eq!(head, "전체 6.7 GB");
        assert!(bar.is_none());

        assert_eq!(
            format_free(312 * G, Some(Path::new(r"D:\minecraft-backup\참나무 마을"))),
            "D 드라이브에 312 GB 남음"
        );
        assert_eq!(format_free(312 * G, None), "312 GB 남음");
    }

    #[test]
    fn causes_and_manual_captions_are_clear() {
        assert_eq!(format_cause(&Cause::Every { minutes: 180 }), "3시간마다");
        assert_eq!(format_cause(&Cause::Every { minutes: 30 }), "30분마다");
        assert_eq!(format_cause(&Cause::OnStop), "서버를 끌 때");
        assert_eq!(format_cause(&Cause::BeforeRestore), "되살리기 직전");
        assert_eq!(format_cause(&Cause::BeforeCoreChange), "코어 바꾸기 직전");
        assert_eq!(format_cause(&Cause::BeforeContent), "콘텐츠 바꾸기 직전");
        assert_eq!(format_cause(&Cause::BeforeWorld), "월드 바꾸기 직전");
        assert_eq!(format_cause(&Cause::BeforePack), "모드팩 업데이트 직전");
        let later = serde_json::from_str::<Cause>(r#"{"before_update":{"to":"27.1"}}"#);
        assert_eq!(format_cause(&later.unwrap()), "백업");
        assert_eq!(
            format_cause(&Cause::Schedule {
                name: "밤 백업".into()
            }),
            "밤 백업"
        );

        let mut info = BackupInfo {
            id: "m1".into(),
            at: SystemTime::now(),
            cause: Cause::Manual,
            note: "네더 원정 전".into(),
            kind: ServerKind::Paper,
            game: "26.4.1".into(),
            new_bytes: 0,
            whole_bytes: 0,
            left_out: 2,
            kept: false,
            stamp: String::new(),
        };
        assert_eq!(format_manual_caption(&info), "네더 원정 전 · 파일 2개 제외");
        info.note.clear();
        assert_eq!(format_manual_caption(&info), "파일 2개 제외");
        info.left_out = 0;
        info.cause = Cause::BeforeRestore;
        assert_eq!(format_manual_caption(&info), "되살리기 직전");
    }

    #[test]
    fn export_filename_sanitizes_server_name() {
        let local = Local {
            year: 2026,
            month: 12,
            day: 27,
            hour: 19,
            minute: 51,
            second: 0,
            weekday: 6,
        };
        let at = WindowsClock.system(&local).unwrap();
        assert_eq!(
            format_export_name("참나무 마을", at),
            "참나무 마을 2026-12-27 19.51.zip"
        );
        assert_eq!(
            format_export_name("a:b/c*?", at),
            "a_b_c__ 2026-12-27 19.51.zip"
        );
    }
}
