//! What is remembered for each server beside what is in its folder: how it is
//! backed up and its schedules. The records are in the app's own folder, so that
//! a folder got from someone else brings no commands along.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use uuid::Uuid;

use crate::paths::{Paths, is_file_name};
use crate::store::{read_json, write_json};
use crate::{Error, Result};

/// The id of the schedule that the interval of the automatic backups is.
pub const AUTO_BACKUP: &str = "auto-backup";
const AUTO_BACKUP_NAME: &str = "자동 백업";
/// Every how many hours a new server is backed up, in minutes.
const NEW_SERVER_MINUTES: u32 = 180;

const DEFAULT_KEEP_DAYS: u32 = 14;
const DEFAULT_LIMIT_GB: u32 = 20;

/// The intervals that can be chosen, in minutes. Each divides a day, so that
/// they can be counted from midnight.
const INTERVALS: [u32; 6] = [15, 30, 60, 180, 360, 720];
/// The most schedules of a server, and the most steps of a schedule.
const MAX_SCHEDULES: usize = 32;
const MAX_STEPS: usize = 32;
const MAX_NAME: usize = 64;
const MAX_ID: usize = 64;
const MAX_TEXT: usize = 256;
const MAX_WAIT_SECONDS: u32 = 2 * 60 * 60;
/// The seven bits of `Days` that stand for a day.
const WEEK: u8 = 0x7f;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plans {
    pub backup: BackupPlan,
    pub schedules: Vec<Schedule>,
}

impl Plans {
    /// What a server that is made here starts with: a backup every three hours
    /// and one whenever it stops.
    pub fn for_new_server() -> Plans {
        let mut plans = Plans::default();
        plans.backup.on_stop = true;
        plans.set_auto_backup(Some(When::Every {
            minutes: NEW_SERVER_MINUTES,
        }));
        plans
    }

    pub fn auto_backup(&self) -> Option<&Schedule> {
        self.schedules.iter().find(|one| one.id == AUTO_BACKUP)
    }

    /// Sets when the automatic backups are made; `None` is never, and takes
    /// their schedule away.
    pub fn set_auto_backup(&mut self, when: Option<When>) {
        let Some(when) = when else {
            self.schedules.retain(|one| one.id != AUTO_BACKUP);
            return;
        };
        match self.schedules.iter_mut().find(|one| one.id == AUTO_BACKUP) {
            Some(auto) => {
                auto.when = when;
                auto.on = true;
                auto.name = AUTO_BACKUP_NAME.to_string();
                auto.steps = vec![Step::Backup];
            }
            None => self.schedules.push(Schedule {
                id: AUTO_BACKUP.to_string(),
                name: AUTO_BACKUP_NAME.to_string(),
                on: true,
                when,
                steps: vec![Step::Backup],
                only_running: true,
                last: None,
            }),
        }
    }

    /// Whether all of it may be written.
    fn check(&self) -> Result<()> {
        if self.schedules.len() > MAX_SCHEDULES {
            return Err(Error::BadSchedule(BadSchedule::TooMany));
        }
        self.schedules.iter().try_for_each(Schedule::check)
    }
}

/// How the backups of a server are kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupPlan {
    /// Where they are. `None` until the first one, which takes the default
    /// place.
    pub dir: Option<PathBuf>,
    pub on_stop: bool,
    /// Automatic ones older than this go. `None` keeps them.
    pub keep_days: Option<u32>,
    /// What all backups of the server may take on the disk, in GB.
    pub limit_gb: Option<u32>,
}

impl Default for BackupPlan {
    fn default() -> BackupPlan {
        BackupPlan {
            dir: None,
            on_stop: false,
            keep_days: Some(DEFAULT_KEEP_DAYS),
            limit_gb: Some(DEFAULT_LIMIT_GB),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schedule {
    pub id: String,
    pub name: String,
    pub on: bool,
    pub when: When,
    /// Done one after the other.
    pub steps: Vec<Step>,
    /// Nothing is done while the server is off.
    pub only_running: bool,
    pub last: Option<LastRun>,
}

impl Schedule {
    /// An id for a new schedule, which none ever had: a run of one that was
    /// deleted may still go on under its id.
    pub fn new_id() -> String {
        Uuid::new_v4().to_string()
    }

    pub fn check(&self) -> Result<()> {
        let refused = |why| Err(Error::BadSchedule(why));
        // It is written to the log as it is.
        let is_plain = |c: char| c.is_ascii_alphanumeric() || c == '-';
        if !(1..=MAX_ID).contains(&self.id.len()) || !self.id.chars().all(is_plain) {
            return refused(BadSchedule::Id);
        }
        // Only its time can be changed: it must not come to do something else.
        if self.id == AUTO_BACKUP && (self.name != AUTO_BACKUP_NAME || self.steps != [Step::Backup])
        {
            return refused(BadSchedule::Reserved);
        }
        if !is_line(&self.name, MAX_NAME) {
            return refused(BadSchedule::Name);
        }
        match self.when {
            When::Every { minutes } if !INTERVALS.contains(&minutes) => {
                return refused(BadSchedule::Minutes);
            }
            When::Daily { at } | When::Weekly { at, .. } | When::Monthly { at, .. }
                if at.hour > 23 || at.minute > 59 =>
            {
                return refused(BadSchedule::Time);
            }
            When::Weekly { days, .. } if days.0 == 0 || days.0 & !WEEK != 0 => {
                return refused(BadSchedule::NoDays);
            }
            When::Monthly { day, .. } if !(1..=31).contains(&day) => {
                return refused(BadSchedule::Day);
            }
            _ => {}
        }
        if self.steps.len() > MAX_STEPS {
            return refused(BadSchedule::TooMany);
        }
        if self.on && self.steps.is_empty() {
            return refused(BadSchedule::NoSteps);
        }
        for step in &self.steps {
            match step {
                // A line break would make a second command of the rest.
                Step::Say { text } | Step::Command { text } if !is_line(text, MAX_TEXT) => {
                    return refused(BadSchedule::Text);
                }
                Step::Wait { seconds } if !(1..=MAX_WAIT_SECONDS).contains(seconds) => {
                    return refused(BadSchedule::Wait);
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// Whether this is one line of text that says something.
fn is_line(text: &str, longest: usize) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= longest
        && !text.chars().any(char::is_control)
}

/// When a schedule is due, by the clock of the PC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum When {
    /// Counted from midnight.
    Every {
        minutes: u32,
    },
    Daily {
        at: TimeOfDay,
    },
    Weekly {
        days: Days,
        at: TimeOfDay,
    },
    /// A month without the day takes its last one.
    Monthly {
        day: u8,
        at: TimeOfDay,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeOfDay {
    pub hour: u8,
    pub minute: u8,
}

/// Days of the week: bit 0 is Monday.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Days(pub u8);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Step {
    Say { text: String },
    Command { text: String },
    Wait { seconds: u32 },
    Power { action: Power },
    Backup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Power {
    Start,
    Stop,
    Restart,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastRun {
    #[serde(with = "unix_seconds")]
    pub at: std::time::SystemTime,
    pub result: RunResult,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunResult {
    Done,
    SkippedOff,
    SkippedNobody,
    Missed,
    Stopped,
    /// `step` is the one that failed, and `kind` what went wrong, without the
    /// text of the error.
    Failed {
        step: u32,
        kind: String,
    },
}

/// Why a schedule cannot be saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadSchedule {
    Name,
    Minutes,
    Time,
    Day,
    NoDays,
    NoSteps,
    Text,
    Wait,
    TooMany,
    /// The automatic backup with another name or other steps than its own.
    Reserved,
    /// An id that the app does not make.
    Id,
}

/// A time as whole seconds since 1970.
pub(crate) mod unix_seconds {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use serde::de::Error;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(at: &SystemTime, serializer: S) -> Result<S::Ok, S::Error> {
        let since = at.duration_since(UNIX_EPOCH).unwrap_or_default();
        serializer.serialize_u64(since.as_secs())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<SystemTime, D::Error> {
        let seconds = u64::deserialize(deserializer)?;
        UNIX_EPOCH
            .checked_add(Duration::from_secs(seconds))
            .ok_or_else(|| D::Error::custom("no such time"))
    }
}

/// The records of all servers, one file for each.
pub struct PlanStore {
    dir: PathBuf,
    /// Held from reading a record to writing it, so that no change is lost.
    changing: Mutex<()>,
    /// See [`PlanStore::moves`].
    moves: Mutex<HashMap<String, u64>>,
    changed: watch::Sender<u64>,
}

impl PlanStore {
    pub fn open(paths: &Paths) -> PlanStore {
        PlanStore {
            dir: paths.state.join("plans"),
            changing: Mutex::new(()),
            moves: Mutex::default(),
            changed: watch::Sender::new(0),
        }
    }

    /// What is remembered for the server. A record that cannot be read is an
    /// error, not an empty one: the next change would be written over it.
    pub fn get(&self, id: &str) -> Result<Plans> {
        let file = self.file(id)?;
        let plans: Plans = read_json(&file)?.unwrap_or_default();
        // What was not written by `change` is not to be acted on either.
        plans.check().map_err(|why| Error::Json {
            path: file,
            source: serde::de::Error::custom(why),
        })?;
        Ok(plans)
    }

    /// Removes what is written down under `id`, if anything: of a server that
    /// was never listed.
    pub(crate) fn forget(&self, id: &str) -> Result<()> {
        let _changing = self.changing.lock().unwrap_or_else(PoisonError::into_inner);
        let file = self.file(id)?;
        match std::fs::remove_file(&file) {
            Err(source) if source.kind() != ErrorKind::NotFound => {
                Err(Error::Io { path: file, source })
            }
            _ => Ok(()),
        }
    }

    /// Changes the record of the server and gives what it is then. Nothing is
    /// written if `change` fails or leaves what cannot pass the check. `change`
    /// must not change a record itself: it would wait for itself.
    pub fn change(&self, id: &str, change: impl FnOnce(&mut Plans) -> Result<()>) -> Result<Plans> {
        let _changing = self.changing.lock().unwrap_or_else(PoisonError::into_inner);
        let before = self.get(id)?;
        let mut plans = before.clone();
        change(&mut plans)?;
        if plans == before {
            return Ok(plans);
        }
        plans.check()?;
        std::fs::create_dir_all(&self.dir).map_err(|source| match source.kind() {
            ErrorKind::StorageFull => Error::DiskFull { need: None },
            _ => Error::Io {
                path: self.dir.clone(),
                source,
            },
        })?;
        write_json(&self.file(id)?, &plans)?;
        if plans.backup.dir != before.backup.dir {
            let mut moves = self.moves.lock().unwrap_or_else(PoisonError::into_inner);
            *moves.entry(id.to_string()).or_default() += 1;
        }
        self.changed.send_modify(|count| *count += 1);
        Ok(plans)
    }

    /// How often the server was given another backup folder in this run, also if it has the
    /// one of before again. Asks no disk.
    pub(crate) fn moves(&self, id: &str) -> u64 {
        let moves = self.moves.lock().unwrap_or_else(PoisonError::into_inner);
        moves.get(id).copied().unwrap_or(0)
    }

    /// Goes up with each record that is written, once it is there. Asks no disk.
    pub(crate) fn count(&self) -> u64 {
        *self.changed.borrow()
    }

    /// Changes whenever a record was written.
    pub fn changed(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    fn file(&self, id: &str) -> Result<PathBuf> {
        // The id of an added folder is whatever its `server.json` says.
        if !is_file_name(id) {
            return Err(Error::BadName(id.to_string()));
        }
        Ok(self.dir.join(format!("{id}.json")))
    }
}
