//! What a server uses, and the last half hour of it.

use std::collections::VecDeque;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDiskFreeSpaceW};

use crate::config::world_path;
use crate::net_agent::NetState;
use crate::ping::Players;
use crate::run::record::is_record;
use crate::store::Pace;

/// How far back the readings and marks are kept, whatever pace is chosen: as far as
/// the longest curve reaches.
pub const KEPT: Duration = Pace::FiveSeconds.span();
/// How much longer than that a reading is kept: a curve that moves on still shows
/// what leaves it, and the last one before its left edge says how it comes in.
const LEAVING: Duration = Duration::from_secs(15);
/// How much longer a time can seem than the PC was awake in it without a sleep:
/// the two are counted by different clocks, and a sleep is longer.
const CLOCKS_APART: Duration = Duration::from_secs(1);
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

/// Something that happened lately.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mark {
    /// When it was, counted as the readings are.
    pub at: Duration,
    pub kind: MarkKind,
}

/// What was read of a server at one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Reading {
    /// When, since the first moment of the run.
    pub at: Duration,
    /// Whether nothing is known of the time right before it: the PC slept, or
    /// readings were missed.
    pub after_gap: bool,
    pub usage: Usage,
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
    /// What was read lately, the oldest first: all that is [`KEPT`], and a little
    /// before that. Each has its own time, and some are closer together
    /// than others.
    pub history: Arc<Vec<Reading>>,
    /// The oldest first. None is later than `history_now`.
    pub marks: Vec<Mark>,
    /// The number of the run that `history` and `marks` began with: the last
    /// there was, also once it has ended. Zero before the first.
    pub history_run: u64,
    /// The moment this is of, counted as the times of the readings are. It never goes
    /// back within a run.
    pub history_now: Duration,
    /// Whether the last reading still stands for that moment: the next one is not
    /// overdue.
    pub history_holds: bool,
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
            history: Arc::default(),
            marks: Vec::new(),
            history_run: 0,
            history_now: Duration::ZERO,
            history_holds: false,
            players: Players::default(),
            net: NetState::default(),
        }
    }
}

impl Overview {
    /// The readings of the last `span`, the oldest first.
    pub fn lately(&self, span: Duration) -> impl DoubleEndedIterator<Item = &Reading> {
        let from = self.history_now.saturating_sub(span);
        let older = self.history.partition_point(|of| of.at < from);
        self.history[older..].iter()
    }
}

/// What is known of the network at a reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetRead {
    /// This much a second, on average since the last report that was told of.
    New(Net),
    /// Nothing new was told since the last reading: it is told of less often than
    /// it is read. What there was last stands until the next.
    Awaited,
    Unknown,
}

/// After how long without a reading some were missed, which were to come every `pace`.
fn overdue(pace: Duration) -> Duration {
    2 * pace + Duration::from_secs(1)
}

/// The latest readings of one run, and what happened in it and
/// since it ended.
///
/// The clock it is given goes on while the PC sleeps, so that time is a gap.
#[derive(Debug, Clone, Default)]
pub struct History {
    /// The moment from which the times are counted: that it was begun at, or else
    /// the first it was told of.
    start: Option<Instant>,
    /// When the last reading was.
    read: Option<Instant>,
    /// Whether some were missed since then, at the pace they were to come at.
    missed: bool,
    readings: Arc<Vec<Reading>>,
    /// The oldest first.
    marks: VecDeque<(Duration, MarkKind)>,
}

impl History {
    /// A history with nothing in it, whose times are counted from `at`.
    pub fn since(at: Instant) -> History {
        History {
            start: Some(at),
            ..History::default()
        }
    }

    /// Takes what was measured over the time `over` that ends at `at`, as long as the
    /// PC was awake since the reading before. A little late leaves no gap, by the
    /// `pace` that it was to be read at, and a sleep does. The network of `usage`
    /// does not count: `net` tells of it.
    pub fn push(
        &mut self,
        at: Instant,
        usage: Usage,
        over: Duration,
        pace: Duration,
        net: NetRead,
    ) {
        self.start.get_or_insert(at);
        let time = self.time(at);
        let last = self.readings.last().copied();
        if last.is_some_and(|last| last.at > time) {
            return;
        }
        let after_gap = last.is_some_and(|last| {
            let since = time - last.at;
            self.missed || since > over + CLOCKS_APART || since > overdue(pace)
        });
        self.missed = false;
        let net = match net {
            NetRead::New(net) => Some(net),
            NetRead::Awaited => last.and_then(|last| last.usage.net),
            NetRead::Unknown => None,
        };
        // Only copied while someone still looks at how it was.
        let readings = Arc::make_mut(&mut self.readings);
        let gone = readings.partition_point(|of| of.at + KEPT + LEAVING < time);
        readings.drain(..gone);
        readings.push(Reading {
            at: time,
            after_gap,
            usage: Usage { net, ..usage },
        });
        self.read = Some(at);
    }

    /// The readings, the oldest first.
    pub fn readings(&self) -> &Arc<Vec<Reading>> {
        &self.readings
    }

    /// The readings were to come every `pace` until `now`, and are to come at another
    /// from then on. What is overdue by then stays missing.
    pub(crate) fn pace_ends(&mut self, now: Instant, pace: Duration) {
        let since = |at| now.saturating_duration_since(at);
        self.missed |= self.read.is_some_and(|at| since(at) > overdue(pace));
    }

    /// Whether at `now` nothing is missing: the next reading is not overdue by its
    /// `pace`. And the PC has not slept since the last: it was `awake` for all of the
    /// time.
    pub(crate) fn is_up_to_date(&self, now: Instant, pace: Duration, awake: Duration) -> bool {
        self.read.is_some_and(|at| {
            let since = now.saturating_duration_since(at);
            !self.missed && since <= overdue(pace) && since <= awake + CLOCKS_APART
        })
    }

    /// The time of the last reading.
    #[cfg(test)]
    pub(crate) fn last(&self) -> Option<Duration> {
        self.readings.last().map(|last| last.at)
    }

    pub fn mark(&mut self, at: Instant, kind: MarkKind) {
        self.start.get_or_insert(at);
        let time = self.time(at);
        self.marks.retain(|(of, _)| *of + KEPT >= time);
        if self.marks.len() == MAX_MARKS {
            // Someone who joins again and again is not to hide a crash.
            let joined = |(_, kind): &(Duration, MarkKind)| matches!(kind, MarkKind::Joined(_));
            let least = self.marks.iter().position(joined).unwrap_or(0);
            self.marks.remove(least);
        }
        self.marks.push_back((time, kind));
    }

    /// Those that are kept at `now`, the oldest first.
    pub fn marks(&self, now: Duration) -> Vec<Mark> {
        let shown = self.marks.iter().filter(|(of, _)| *of + KEPT >= now);
        let mark = |(of, kind): &(Duration, MarkKind)| Mark {
            at: *of,
            kind: kind.clone(),
        };
        shown.map(mark).collect()
    }

    /// The time of `at`, counted from the start.
    pub(crate) fn time(&self, at: Instant) -> Duration {
        at.saturating_duration_since(self.start.unwrap_or(at))
    }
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
            // Also the record of the performance, which is the app's log of it.
            if let [folder] = place.as_slice()
                && is_record(
                    dir,
                    &format!("{folder}/{}", entry.file_name().to_string_lossy()),
                )
            {
                part = Some(Part::Logs);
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
pub fn drive_free(dir: &Path) -> Option<u64> {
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

/// How much the drive that `dir` is on gives out at once: every file takes whole ones of
/// these. `None` if it does not say.
pub(crate) fn drive_unit(dir: &Path) -> Option<u64> {
    let units = dir.as_os_str().encode_wide();
    let path: Vec<u16> = units.chain([u16::from(b'\\'), 0]).collect();
    let (mut sectors, mut bytes, mut free, mut all) = (0, 0, 0, 0);
    // SAFETY: the path ends in a zero, and the numbers outlive the call.
    let done =
        unsafe { GetDiskFreeSpaceW(path.as_ptr(), &mut sectors, &mut bytes, &mut free, &mut all) };
    (done != 0).then(|| u64::from(sectors) * u64::from(bytes))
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

    fn usage(cpu: f32) -> Usage {
        Usage {
            cpu,
            ..Usage::default()
        }
    }

    fn millis(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    fn seconds(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    /// Reads `history` at these times, in milliseconds, each over the time since the
    /// one before.
    fn read(history: &mut History, start: Instant, at: impl IntoIterator<Item = u64>) {
        let mut last = history.last().unwrap_or_default().as_millis() as u64;
        for at in at {
            let over = millis(at - last);
            let usage = usage(at as f32);
            history.push(
                start + millis(at),
                usage,
                over,
                seconds(5),
                NetRead::Unknown,
            );
            last = at;
        }
    }

    fn times(history: &History) -> Vec<u128> {
        history
            .readings
            .iter()
            .map(|of| of.at.as_millis())
            .collect()
    }

    fn has_gap(history: &History) -> bool {
        history.readings.iter().any(|of| of.after_gap)
    }

    #[test]
    fn each_reading_keeps_its_value_and_its_time() {
        let start = Instant::now();
        let mut history = History::since(start);
        // Every half a second, then every five, every second and every two.
        let at = [
            500, 1000, 1500, 6500, 11_500, 12_500, 13_500, 15_500, 17_500,
        ];
        read(&mut history, start, at);
        assert_eq!(times(&history), at.map(u128::from));
        let values = history.readings.iter().map(|of| of.usage.cpu);
        assert_eq!(values.collect::<Vec<_>>(), at.map(|at| at as f32));
        assert!(!has_gap(&history));
    }

    #[test]
    fn a_reading_that_comes_late_leaves_no_gap_and_missed_ones_do() {
        for (pace, late, missed) in [
            (500, 1_990, 2_010),
            (1_000, 2_990, 3_010),
            (5_000, 10_990, 11_010),
        ] {
            let start = Instant::now();
            let mut history = History::since(start);
            let mut at = 0;
            for since in [pace, late, pace, missed, pace] {
                at += since;
                let (at, over) = (start + millis(at), millis(since));
                history.push(at, usage(1.), over, millis(pace), NetRead::Unknown);
            }
            let gaps: Vec<bool> = history.readings.iter().map(|of| of.after_gap).collect();
            assert_eq!(gaps, [false, false, false, true, false], "{pace}");
        }
    }

    #[test]
    fn a_sleep_is_a_gap() {
        let start = Instant::now();
        let mut history = History::since(start);
        read(&mut history, start, [500, 1000]);
        // The PC was awake for half a second of the thirty.
        let after = start + seconds(31);
        history.push(after, usage(7.), millis(500), seconds(60), NetRead::Unknown);
        read(&mut history, start, [31_500]);
        let gaps: Vec<bool> = history.readings.iter().map(|of| of.after_gap).collect();
        assert_eq!(gaps, [false, false, true, false]);
    }

    #[test]
    fn what_is_missing_is_judged_by_the_pace() {
        let start = Instant::now();
        let mut history = History::since(start);
        let up_to_date = |history: &History, at, pace, awake| {
            history.is_up_to_date(start + millis(at), millis(pace), millis(awake))
        };
        assert!(!up_to_date(&history, 0, 500, 0), "nothing was read");
        read(&mut history, start, [500, 1000]);
        assert!(up_to_date(&history, 1700, 500, 700));
        assert!(!up_to_date(&history, 5000, 500, 4000));
        assert!(up_to_date(&history, 5000, 5000, 4000));
        // Of these four seconds it slept more than three.
        assert!(!up_to_date(&history, 5000, 5000, 300));
    }

    #[test]
    fn half_an_hour_is_kept_and_no_more() {
        let start = Instant::now();
        let mut history = History::since(start);
        read(&mut history, start, (1..=8000).map(|n| n * 500));
        let now = history.last().unwrap();
        assert_eq!(now, seconds(4000));
        let overview = Overview {
            history: history.readings.clone(),
            history_now: now,
            ..Overview::default()
        };
        for (pace, minutes) in Pace::ALL.into_iter().zip([2, 5, 10, 30]) {
            let lately = || overview.lately(pace.span());
            assert_eq!(lately().count(), minutes * 120 + 1);
            let first = lately().next().unwrap().at;
            assert_eq!(first, now - seconds(minutes as u64 * 60));
        }
        // A little more, for a curve that moves on.
        assert_eq!(history.readings[0].at, now - KEPT - LEAVING);
        // Nothing of the past comes back.
        history.push(start, usage(9.), seconds(1), seconds(1), NetRead::Unknown);
        assert_eq!(history.last(), Some(now));
    }

    #[test]
    fn the_network_stands_until_the_next_report_and_no_reading_changes() {
        let start = Instant::now();
        let mut history = History::since(start);
        let net = |up| NetRead::New(Net { up, down: 0 });
        let reads = [
            (NetRead::Awaited, None),
            (net(5), Some(5)),
            (NetRead::Awaited, Some(5)),
            (net(9), Some(9)),
            (NetRead::Awaited, Some(9)),
            (NetRead::Unknown, None),
            (NetRead::Awaited, None),
        ];
        for (ix, (read, _)) in reads.into_iter().enumerate() {
            let at = start + seconds(ix as u64 + 1);
            history.push(at, usage(1.), seconds(1), seconds(1), read);
            let ups = history
                .readings
                .iter()
                .map(|of| of.usage.net.map(|net| net.up));
            assert!(ups.eq(reads[..=ix].iter().map(|(_, up)| *up)), "{ix}");
        }
    }

    #[test]
    fn marks_are_at_their_times() {
        let start = Instant::now();
        let mut history = History::since(start);
        history.mark(start + millis(1300), MarkKind::Joined("a".into()));
        history.mark(start + seconds(11), MarkKind::Crashed);
        let marks = |now| -> Vec<Duration> {
            let marks = history.marks(now).into_iter();
            marks.map(|mark| mark.at).collect()
        };
        assert_eq!(marks(seconds(12)), [millis(1300), seconds(11)]);
        assert_eq!(marks(seconds(1802)), [seconds(11)]);
        assert!(marks(seconds(1812)).is_empty());
    }

    #[test]
    fn a_player_who_joins_in_a_loop_does_not_push_out_a_crash() {
        let start = Instant::now();
        let mut history = History::default();
        history.mark(start, MarkKind::Crashed);
        for n in 0..MAX_MARKS * 3 {
            history.mark(start, MarkKind::Joined(n.to_string()));
        }
        let marks = history.marks(Duration::ZERO);
        assert_eq!(marks.len(), MAX_MARKS);
        assert_eq!(marks[0].kind, MarkKind::Crashed);
        let last = MarkKind::Joined((MAX_MARKS * 3 - 1).to_string());
        assert_eq!(marks[MAX_MARKS - 1].kind, last);
        for _ in 0..MAX_MARKS * 2 {
            history.mark(start, MarkKind::Crashed);
        }
        assert_eq!(history.marks(Duration::ZERO).len(), MAX_MARKS);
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
    fn the_record_of_the_performance_counts_as_logs() {
        let dir = tempfile::tempdir().unwrap();
        put(
            dir.path(),
            &[
                // Of a plugin, as any other file, also named like a day.
                ("Performance/config.yml", 4),
                ("Performance/old/2026-12-27.csv", 8),
                ("Performance/2026-12-25.csv", 32),
                ("plugins/performance/2026-12-26.csv", 16),
            ],
        );
        let record = "\u{FEFF}시각,CPU 평균(%),CPU 최고(%),메모리 평균(MB),메모리 최고(MB),보내기(KB/s),받기(KB/s),접속자\r\n";
        for day in ["2026-12-29", "2026-12-28"] {
            let file = dir.path().join(format!("Performance/{day}.csv"));
            std::fs::write(file, record).unwrap();
        }
        let size = folder_size(dir.path(), "world");
        let records = 2 * record.len() as u64;
        assert_eq!((size.logs, size.other, size.content), (records, 44, 16));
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
