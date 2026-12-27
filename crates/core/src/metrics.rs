//! What a server uses, and the last hour of it.

use std::collections::VecDeque;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::time::{Duration, Instant};

use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

use crate::config::world_path;
use crate::net_agent::NetState;
use crate::ping::Players;

/// How many minutes are kept.
const MINUTES: usize = 60;
const MINUTE: Duration = Duration::from_secs(60);
/// How many marks are kept at most.
const MAX_MARKS: usize = 200;

/// What a server sends and receives: bytes, or bytes a second.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Net {
    pub up: u64,
    pub down: u64,
}

/// What a server uses.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Usage {
    /// Of the whole PC, 0 to 100.
    pub cpu: f32,
    pub memory_mb: u32,
    /// In bytes a second, on average since the last look. `None` if it cannot be
    /// told.
    pub net: Option<Net>,
}

/// How large the parts of a server's folder are, in bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FolderSize {
    pub world: u64,
    /// The program itself.
    pub server: u64,
    /// Mods and plugins.
    pub content: u64,
    pub logs: u64,
    pub other: u64,
}

/// The room there is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Space {
    /// As it was when it was counted last. All zero before that.
    pub folder: FolderSize,
    /// What the user may still write on the drive of the server's folder. `None`
    /// until Windows told it once; after that the last it told.
    pub drive_free: Option<u64>,
    pub pc_memory_free_mb: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkKind {
    Joined(String),
    Crashed,
    /// A backup was made: a whole one, or an automatic one.
    Backup {
        manual: bool,
    },
}

/// Something that happened in the last hour.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mark {
    /// Counted as the minutes of the history are: it belongs to the value that
    /// many places before the last.
    pub minutes_ago: u32,
    pub kind: MarkKind,
}

/// All there is to see of a server.
#[derive(Debug, Clone, PartialEq)]
pub struct Overview {
    /// The number of the run that `usage`, `players` and `net` are of, as
    /// `Supervisor::state` gives it. `None` if it does not run.
    pub run: Option<u64>,
    /// `None` if it does not run, or has just been started.
    pub usage: Option<Usage>,
    pub space: Space,
    /// One value a minute, the last one is now. `None` where it did not run or the
    /// PC slept.
    pub history: [Option<Usage>; MINUTES],
    /// The oldest first.
    pub marks: Vec<Mark>,
    pub players: Players,
    /// What it sends and receives, since it started and lately.
    pub net: NetState,
}

impl Default for Overview {
    fn default() -> Overview {
        Overview {
            run: None,
            usage: None,
            space: Space::default(),
            history: [None; MINUTES],
            marks: Vec::new(),
            players: Players::default(),
            net: NetState::default(),
        }
    }
}

/// The last 60 minutes.
///
/// The clock it is given goes on while the PC sleeps, so that time is a gap.
#[derive(Debug, Clone)]
pub struct History {
    /// The first moment it was told of, from which the minutes are counted.
    start: Option<Instant>,
    /// Each minute has its place, which the one an hour later takes over.
    minutes: [Minute; MINUTES],
    /// With the minute of each, the oldest first.
    marks: VecDeque<(u64, MarkKind)>,
}

/// The sums of what was measured in one minute, each value times the seconds it
/// covers: looks can be closer together or further apart.
#[derive(Debug, Clone, Copy, Default)]
struct Minute {
    /// Which one it is.
    number: u64,
    seconds: f64,
    cpu: f64,
    memory_mb: f64,
    /// How many seconds the two below cover.
    net_seconds: f64,
    up: f64,
    down: f64,
}

impl Minute {
    fn add(&mut self, usage: Usage, over: Duration, net_over: Duration) {
        let over = over.as_secs_f64();
        self.seconds += over;
        self.cpu += f64::from(usage.cpu) * over;
        self.memory_mb += f64::from(usage.memory_mb) * over;
        if let Some(net) = usage.net {
            let over = net_over.as_secs_f64();
            self.net_seconds += over;
            self.up += net.up as f64 * over;
            self.down += net.down as f64 * over;
        }
    }

    fn average(&self) -> Option<Usage> {
        (self.seconds > 0.0).then(|| Usage {
            cpu: (self.cpu / self.seconds) as f32,
            memory_mb: (self.memory_mb / self.seconds).round() as u32,
            net: (self.net_seconds > 0.0).then(|| Net {
                up: (self.up / self.net_seconds).round() as u64,
                down: (self.down / self.net_seconds).round() as u64,
            }),
        })
    }
}

impl Default for History {
    fn default() -> History {
        History {
            start: None,
            minutes: [Minute::default(); MINUTES],
            marks: VecDeque::new(),
        }
    }
}

impl History {
    /// Takes what was measured, `None` if there was nothing to measure. It counts
    /// in the minute of `at` for the time it covers: `over`, and its network for
    /// `net_over`.
    pub fn push(&mut self, at: Instant, u: Option<Usage>, over: Duration, net_over: Duration) {
        let number = self.begin(at);
        let Some(usage) = u else { return };
        let minute = &mut self.minutes[place(number)];
        // Later than what is there, or the first of all.
        if number > minute.number {
            *minute = Minute {
                number,
                ..Minute::default()
            };
        }
        if number == minute.number {
            minute.add(usage, over, net_over);
        }
    }

    /// The average of each minute over time, the last one is that of `now`.
    pub fn minutes(&self, now: Instant) -> [Option<Usage>; MINUTES] {
        let last = self.number(now);
        std::array::from_fn(|index| {
            let number = last.checked_sub((MINUTES - 1 - index) as u64)?;
            let minute = &self.minutes[place(number)];
            (minute.number == number).then(|| minute.average())?
        })
    }

    pub fn mark(&mut self, at: Instant, kind: MarkKind) {
        let number = self.begin(at);
        self.marks.retain(|(of, _)| is_shown(*of, number));
        if self.marks.len() == MAX_MARKS {
            // Someone who joins again and again is not to hide a crash.
            let joined = |(_, kind): &(u64, MarkKind)| matches!(kind, MarkKind::Joined(_));
            let least = self.marks.iter().position(joined).unwrap_or(0);
            self.marks.remove(least);
        }
        self.marks.push_back((number, kind));
    }

    /// The oldest first.
    pub fn marks(&self, now: Instant) -> Vec<Mark> {
        let last = self.number(now);
        let shown = self.marks.iter().filter(|(of, _)| is_shown(*of, last));
        let mark = |(of, kind): &(u64, MarkKind)| Mark {
            minutes_ago: last.saturating_sub(*of) as u32,
            kind: kind.clone(),
        };
        shown.map(mark).collect()
    }

    /// The number of the minute `at` is in, which may be the first of all.
    fn begin(&mut self, at: Instant) -> u64 {
        self.start.get_or_insert(at);
        self.number(at)
    }

    fn number(&self, at: Instant) -> u64 {
        let start = self.start.unwrap_or(at);
        at.saturating_duration_since(start).as_secs() / MINUTE.as_secs()
    }
}

fn place(number: u64) -> usize {
    (number % MINUTES as u64) as usize
}

fn is_shown(number: u64, last: u64) -> bool {
    last.saturating_sub(number) < MINUTES as u64
}

/// Counts the server folder `dir`, whose world is called `level_name`. What cannot
/// be read is left out, and so is what a link leads to.
pub fn folder_size(dir: &Path, level_name: &str) -> FolderSize {
    measure(dir, level_name, &|| false).unwrap_or_default()
}

/// `folder_size`, or `None` once `stop` says so.
pub(crate) fn measure(dir: &Path, level_name: &str, stop: &dyn Fn() -> bool) -> Option<FolderSize> {
    let mut size = FolderSize::default();
    let worlds = worlds(level_name);
    // Folders to go through, each with its place below `dir` and what it is part
    // of, unless that is told by what is in it.
    let mut folders = vec![(dir.to_path_buf(), Vec::new(), None)];
    while let Some((folder, place, part)) = folders.pop() {
        if stop() {
            return None;
        }
        // One that has become a link since it was found is counted where that
        // leads. That only makes a number wrong: nothing is changed through it.
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            if stop() {
                return None;
            }
            // Of the entry itself, not of what it leads to.
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_symlink() {
                continue;
            }
            let mut part = part;
            // The many files further down are part of what their folder is.
            if meta.is_dir() || place.is_empty() {
                let mut place: Vec<String> = place.clone();
                place.push(entry.file_name().to_string_lossy().to_lowercase());
                if meta.is_dir() && worlds.contains(&place) {
                    part = Some(Part::World);
                } else if part.is_none() {
                    part = part_of(&place, meta.is_dir());
                }
                if meta.is_dir() {
                    folders.push((entry.path(), place, part));
                    continue;
                }
            }
            let sum = match part {
                Some(Part::World) => &mut size.world,
                Some(Part::Server) => &mut size.server,
                Some(Part::Content) => &mut size.content,
                Some(Part::Logs) => &mut size.logs,
                None => &mut size.other,
            };
            *sum = sum.saturating_add(meta.len());
        }
    }
    Some(size)
}

#[derive(Clone, Copy)]
enum Part {
    World,
    Server,
    Content,
    Logs,
}

/// What an entry right below the server folder is part of, by its place in
/// lowercase.
fn part_of(place: &[String], is_dir: bool) -> Option<Part> {
    let [name] = place else { return None };
    match (name.as_str(), is_dir) {
        ("libraries" | "versions", true) => Some(Part::Server),
        ("mods" | "plugins", true) => Some(Part::Content),
        ("logs" | "crash-reports", true) => Some(Part::Logs),
        (name, false) if name.ends_with(".jar") => Some(Part::Server),
        _ => None,
    }
}

/// Where the world is and the folders some servers put beside it, in lowercase.
fn worlds(level_name: &str) -> Vec<Vec<String>> {
    let world = world_path(level_name).unwrap_or_else(|| "world".to_string());
    let place = |suffix| {
        let world = format!("{world}{suffix}").to_lowercase();
        world.split('/').map(String::from).collect()
    };
    ["", "_nether", "_the_end"].map(place).into()
}

/// What this user may still write to the drive `dir` is on. `None` if Windows does
/// not say.
pub(crate) fn drive_free(dir: &Path) -> Option<u64> {
    // A share has to end in one.
    let units = dir.as_os_str().encode_wide();
    let path: Vec<u16> = units.chain([u16::from(b'\\'), 0]).collect();
    let mut free = 0;
    // SAFETY: the path ends in a zero, `free` outlives the call, and the others
    // may be missing.
    let done = unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (done != 0).then_some(free)
}

/// The share of the whole PC, 0 to 100, of a program that computed for `busy` in a
/// time of `elapsed`, on `processors`. `None` if no time has passed.
pub(crate) fn cpu_share(busy: u64, elapsed: u64, processors: u32) -> Option<f32> {
    let whole = elapsed as f64 * f64::from(processors);
    (whole > 0.0).then(|| (busy as f64 / whole * 100.0).min(100.0) as f32)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::process::Command;
    use std::time::Duration;

    use super::*;

    fn usage(cpu: f32, memory_mb: u32) -> Option<Usage> {
        Some(Usage {
            cpu,
            memory_mb,
            net: None,
        })
    }

    fn seconds(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    /// What was measured over a second, as of the network.
    fn push(history: &mut History, at: Instant, usage: Option<Usage>) {
        history.push(at, usage, seconds(1), seconds(1));
    }

    fn minute(minutes: u64) -> Duration {
        seconds(minutes * 60)
    }

    #[test]
    fn minute_value_is_the_average() {
        let start = Instant::now();
        let mut history = History::default();
        for (at, cpu, memory) in [(0, 10.0, 100), (10, 20.0, 200), (59, 30.0, 300)] {
            push(&mut history, start + seconds(at), usage(cpu, memory));
        }
        push(&mut history, start + seconds(60), usage(50.0, 7));
        // The first look of a new run has no value.
        push(&mut history, start + seconds(61), None);
        let minutes = history.minutes(start + seconds(119));
        assert_eq!(minutes[58..], [usage(20.0, 200), usage(50.0, 7)]);
        assert_eq!(minutes[..58], [None; 58]);
    }

    #[test]
    fn the_network_is_averaged_where_it_is_known() {
        let start = Instant::now();
        let mut history = History::default();
        for net in [None, Some((10, u64::MAX)), Some((30, u64::MAX))] {
            let net = net.map(|(up, down)| Net { up, down });
            let usage = Usage {
                net,
                ..Usage::default()
            };
            push(&mut history, start, Some(usage));
        }
        let net = history.minutes(start)[59].unwrap().net.unwrap();
        assert_eq!((net.up, net.down), (20, u64::MAX));
    }

    /// Such as ten looks of a second and then one of ten seconds: the pace was
    /// changed in the middle of the minute.
    #[test]
    fn a_look_counts_for_the_time_it_covers() {
        let start = Instant::now();
        let mut history = History::default();
        let with = |cpu, memory_mb, up, down| {
            Some(Usage {
                cpu,
                memory_mb,
                net: Some(Net { up, down }),
            })
        };
        for at in 1..=10 {
            history.push(
                start + seconds(at),
                with(0.0, 100, 0, 0),
                seconds(1),
                seconds(1),
            );
        }
        history.push(
            start + seconds(20),
            with(100.0, 300, 1000, 3000),
            seconds(10),
            seconds(10),
        );
        let minute = history.minutes(start + seconds(20))[59];
        assert_eq!(minute, with(50.0, 200, 500, 1500));
    }

    /// Where the network is heard of less often than it is looked at, a rate is
    /// of the time between its two reports.
    #[test]
    fn a_rate_counts_for_the_time_between_its_reports() {
        let start = Instant::now();
        let mut history = History::default();
        let with = |cpu, up| {
            Some(Usage {
                cpu,
                memory_mb: 8,
                net: Some(Net { up, down: 0 }),
            })
        };
        history.push(start, with(80.0, 1000), seconds(1), seconds(10));
        history.push(start, with(20.0, 4000), seconds(5), seconds(2));
        let minute = history.minutes(start)[59];
        assert_eq!(minute, with(30.0, 1500));
    }

    #[test]
    fn gap_from_sleep_is_empty() {
        let start = Instant::now();
        let mut history = History::default();
        push(&mut history, start, None);
        push(&mut history, start + minute(10), usage(1.0, 1));
        push(&mut history, start + minute(25), usage(2.0, 2));
        let minutes = history.minutes(start + minute(25));
        assert_eq!(minutes[59], usage(2.0, 2));
        assert_eq!(minutes[45..59], [None; 14]);
        assert_eq!(minutes[44], usage(1.0, 1));
        // Also while nothing new comes.
        let minutes = history.minutes(start + minute(30));
        assert_eq!((minutes[54], minutes[59]), (usage(2.0, 2), None));
    }

    #[test]
    fn stopped_minutes_are_none() {
        let start = Instant::now();
        let mut history = History::default();
        push(&mut history, start, None);
        push(&mut history, start + seconds(10), None);
        assert_eq!(history.minutes(start + seconds(10)), [None; 60]);
    }

    #[test]
    fn an_hour_is_kept_and_no_more() {
        let start = Instant::now();
        let mut history = History::default();
        for at in 0..=200 {
            push(&mut history, start + minute(at), usage(1.0, at as u32));
        }
        let minutes = history.minutes(start + minute(200));
        let memory: Vec<u32> = minutes.iter().map(|u| u.unwrap().memory_mb).collect();
        assert_eq!(memory, (141..=200).collect::<Vec<_>>());
        // Nothing of the past comes back.
        push(&mut history, start + minute(140), usage(9.0, 9));
        assert_eq!(history.minutes(start + minute(200)), minutes);
        assert_eq!(history.minutes(start + minute(260)), [None; 60]);
    }

    #[test]
    fn marks_are_at_the_minute_of_their_value() {
        let start = Instant::now();
        let mut history = History::default();
        push(&mut history, start, usage(1.0, 1));
        history.mark(start + seconds(59), MarkKind::Joined("a".into()));
        history.mark(start + seconds(61), MarkKind::Crashed);
        let marks = |now| -> Vec<(u32, MarkKind)> {
            let marks = history.marks(now).into_iter();
            marks.map(|mark| (mark.minutes_ago, mark.kind)).collect()
        };
        let joined = MarkKind::Joined("a".to_string());
        assert_eq!(
            marks(start + seconds(62)),
            [(1, joined), (0, MarkKind::Crashed)]
        );
        assert_eq!(marks(start + minute(60)), [(59, MarkKind::Crashed)]);
        assert_eq!(marks(start + minute(61)), []);
    }

    #[test]
    fn a_player_who_joins_in_a_loop_does_not_push_out_a_crash() {
        let start = Instant::now();
        let mut history = History::default();
        history.mark(start, MarkKind::Crashed);
        for n in 0..MAX_MARKS * 3 {
            history.mark(start, MarkKind::Joined(n.to_string()));
        }
        let marks = history.marks(start);
        assert_eq!(marks.len(), MAX_MARKS);
        assert_eq!(marks[0].kind, MarkKind::Crashed);
        let last = MarkKind::Joined((MAX_MARKS * 3 - 1).to_string());
        assert_eq!(marks[MAX_MARKS - 1].kind, last);
        for _ in 0..MAX_MARKS * 2 {
            history.mark(start, MarkKind::Crashed);
        }
        assert_eq!(history.marks(start).len(), MAX_MARKS);
    }

    /// Makes files of so many bytes.
    fn put(dir: &Path, files: &[(&str, usize)]) {
        for (name, size) in files {
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, vec![0; *size]).unwrap();
        }
    }

    #[test]
    fn folder_size_by_kind() {
        let dir = tempfile::tempdir().unwrap();
        put(
            dir.path(),
            &[
                ("world/level.dat", 1),
                ("world/region/r.0.0.mca", 2),
                ("World_Nether/DIM-1/r.mca", 4),
                ("world_the_end/r.mca", 8),
                ("mods/a.jar", 16),
                ("plugins/b/config.yml", 32),
                ("logs/latest.log", 64),
                ("crash-reports/a.txt", 128),
                ("libraries/a/b.jar", 256),
                ("versions/1/server.jar", 512),
                ("Server.JAR", 1024),
                ("server.properties", 2048),
                ("config/a.jar", 4096),
                ("world_old/level.dat", 8192),
                ("other/world/x", 16384),
            ],
        );
        let expected = FolderSize {
            world: 15,
            content: 48,
            logs: 192,
            server: 1792,
            other: 2048 + 4096 + 8192 + 16384,
        };
        assert_eq!(folder_size(dir.path(), "world"), expected);
    }

    #[test]
    fn the_world_is_the_one_the_settings_name() {
        let dir = tempfile::tempdir().unwrap();
        put(
            dir.path(),
            &[
                ("world/a", 1),
                ("maps/Seoul/a", 2),
                ("maps/seoul_nether/a", 4),
                ("maps/busan/a", 8),
            ],
        );
        let size = folder_size(dir.path(), "maps\\seoul");
        assert_eq!((size.world, size.other), (6, 9));
        // Never one outside the folder.
        let size = folder_size(&dir.path().join("maps"), "../world");
        assert_eq!((size.world, size.other), (0, 14));
        assert_eq!(
            folder_size(&dir.path().join("none"), "world"),
            FolderSize::default()
        );
    }

    #[test]
    fn folder_size_does_not_follow_links() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        put(outside.path(), &[("a", 1000), ("b/c", 1000)]);
        put(dir.path(), &[("mods/a.jar", 1)]);
        for link in ["world", "mods\\more"] {
            // A junction, which needs no rights.
            let made = Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(dir.path().join(link))
                .arg(outside.path())
                .output()
                .unwrap();
            assert!(made.status.success(), "{made:?}");
        }
        let expected = FolderSize {
            content: 1,
            ..FolderSize::default()
        };
        assert_eq!(folder_size(dir.path(), "world"), expected);
    }

    #[test]
    fn a_file_counts_once_for_each_of_its_names() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), &[("a", 5)]);
        std::fs::hard_link(dir.path().join("a"), dir.path().join("b")).unwrap();
        assert_eq!(folder_size(dir.path(), "world").other, 10);
    }

    #[test]
    fn counting_can_be_stopped() {
        let dir = tempfile::tempdir().unwrap();
        for n in 0..10 {
            put(dir.path(), &[(&format!("{n}/a"), 1)]);
        }
        let asked = Cell::new(0);
        let stop = || {
            asked.set(asked.get() + 1);
            asked.get() > 5
        };
        assert_eq!(measure(dir.path(), "world", &stop), None);
        // Also where there is nothing in it, or nothing at all.
        let empty = dir.path().join("empty");
        assert_eq!(measure(&empty, "world", &|| true), None);
        assert_eq!(asked.get(), 6);
    }

    #[test]
    fn a_drive_has_room() {
        let dir = tempfile::tempdir().unwrap();
        assert!(drive_free(dir.path()).is_some_and(|free| free > 0));
        assert_eq!(drive_free(&dir.path().join("none")), None);
    }

    #[test]
    fn cpu_is_a_share_of_the_whole_pc() {
        assert_eq!(cpu_share(100, 100, 4), Some(25.0));
        assert_eq!(cpu_share(400, 100, 4), Some(100.0));
        // Windows counts the two in steps of their own.
        assert_eq!(cpu_share(500, 100, 4), Some(100.0));
        assert_eq!(cpu_share(0, 100, 4), Some(0.0));
        assert_eq!(cpu_share(1, 0, 4), None);
        assert_eq!(cpu_share(1, 1, 0), None);
    }
}
