//! Backups, restoring, schedules and the start after a crash, with real servers:
//!
//!     MCSM_ACCEPT_EULA=yes cargo test -p mcsm-core --release --test live -- --ignored --test-threads=1 stage2::
//!
//! What a trial finds to be other than the design says is noted and the trial goes
//! on, so that one run shows all of it. It fails at its end.

use super::*;

use std::time::SystemTime;

use async_trait::async_trait;
use mcsm_core::backup::{Auto, BackupInfo, Backups, Cause, Tab, What};
use mcsm_core::plans::{LastRun, Power, RunResult, Schedule, Step, TimeOfDay, When};
use mcsm_core::run::{ConsoleLine, RunSnapshot};
use mcsm_core::schedule::{Hands, Schedules, Told, WindowsClock};
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;

/// The block that is in the world when a backup is made, and the one after it.
const THEN: &str = "minecraft:gold_block";
const LATER: &str = "minecraft:diamond_block";
const AT: &str = "0 200 0";
const MOTD_THEN: &str = "백업한 때";
const MOTD_LATER: &str = "바꾼 뒤";
/// A file that is put into the server folder after a backup.
const AFTER: &str = "after-backup.txt";
const MESSAGE: &str = "5분 뒤 서버를 다시 시작합니다";
/// In a line of a server, without regard to case, these can speak of a damaged
/// world.
const DAMAGE: [&str; 13] = [
    "corrupt",
    "damaged",
    "level.dat",
    "region file",
    "regionfile",
    "exception reading",
    "failed to read",
    "failed to load",
    "couldn't load",
    "could not load",
    "wrong location",
    "truncated",
    "oversized",
];

/// What the manager does for the schedules, as far as these trials need it.
struct Joined {
    world: Arc<World>,
    backups: Arc<Backups>,
}

#[async_trait]
impl Hands for Joined {
    fn servers(&self) -> Vec<String> {
        self.world.ctx.store.ids()
    }

    fn state(&self, id: &str) -> watch::Receiver<RunSnapshot> {
        self.world.supervisor.state(id)
    }

    fn send(&self, id: &str, run: u64, line: &str) -> mcsm_core::Result<()> {
        self.world.supervisor.send_to(id, run, line)
    }

    async fn start(&self, id: &str) -> Result<(), StartError> {
        self.backups.until_free(id).await;
        room().await;
        self.world.keep_local(id);
        let before = self.state(id).borrow().last_run;
        self.world.supervisor.start(id, false).await?;
        let mut state = self.state(id);
        let settled = state
            .wait_for(|now| {
                now.last_run > before && !matches!(now.state, RunState::Starting { .. })
            })
            .await
            .map(|now| now.state.clone());
        match settled {
            Ok(RunState::Running { .. }) => {
                let pid = self.world.pid(id);
                self.world.used.lock().unwrap().0.insert(pid);
                Ok(())
            }
            _ => Err(Error::NotRunning(id.to_string()).into()),
        }
    }

    async fn stop(&self, id: &str, _starts_again: bool) -> mcsm_core::Result<()> {
        self.world.supervisor.stop(id).await
    }

    async fn backup(&self, id: &str, cause: Cause) -> mcsm_core::Result<Auto> {
        self.backups.auto(id, cause).await
    }
}

/// One server with its backups and its schedules.
struct Rig {
    world: Arc<World>,
    id: String,
    dir: PathBuf,
    /// Older than 1.13: no `forceload` and no `execute`.
    old: bool,
    backups: Arc<Backups>,
    schedules: Arc<Schedules>,
    told: Mutex<broadcast::Receiver<Told>>,
    working: JoinHandle<()>,
    wrong: Mutex<Vec<String>>,
    /// A backup of the running server has failed: those that trial 2 needs are
    /// then made with the server off, so that restoring is still tried.
    cannot_while_on: AtomicBool,
}

impl Rig {
    async fn new(world: Arc<World>, order: Order) -> Rig {
        let old = order.game == "1.12.2";
        let installed = world.install(order).await;
        let Server { dir, config } = installed.server;
        let id = config.id.clone();
        let backups = Backups::new(world.ctx.clone(), world.supervisor.clone());
        let joined = Arc::new(Joined {
            world: world.clone(),
            backups: backups.clone(),
        });
        let store = world.ctx.store.clone();
        let schedules = Schedules::new(
            world.ctx.plans.clone(),
            joined,
            Arc::new(WindowsClock),
            Arc::new(move || store.settings()),
        );
        let told = Mutex::new(schedules.told());
        let working = tokio::spawn(schedules.clone().work());
        Rig {
            world,
            id,
            dir,
            old,
            backups,
            schedules,
            told,
            working,
            wrong: Mutex::default(),
            cannot_while_on: AtomicBool::new(false),
        }
    }

    fn note(&self, text: impl AsRef<str>) {
        self.world.note(text);
    }

    /// Notes whether something is as the design says.
    fn check(&self, is_so: bool, what: impl AsRef<str>) -> bool {
        let what = what.as_ref();
        if is_so {
            self.note(format!("as designed: {what}"));
        } else {
            self.note(format!("NOT AS DESIGNED: {what}"));
            self.wrong.lock().unwrap().push(what.to_string());
        }
        is_so
    }

    /// Fails if anything was not as designed.
    async fn end(self) {
        if self.is_on() {
            self.world.stop(&self.id).await;
        }
        self.world.keep_console(&self.id);
        self.working.abort();
        let _ = self.working.await;
        let wrong = self.wrong.into_inner().unwrap();
        assert!(wrong.is_empty(), "not as designed: {wrong:#?}");
    }

    fn state(&self) -> RunState {
        self.world.supervisor.state(&self.id).borrow().state.clone()
    }

    fn is_on(&self) -> bool {
        matches!(self.state(), RunState::Running { .. })
    }

    async fn start(&self) {
        let before = self.last_line();
        let took = self.world.start(&self.id).await;
        self.note(format!("started in {}", seconds(took)));
        self.is_done_when_on(before).await;
    }

    /// A server counts as on once players can join, which it says itself with
    /// `Done (`. Looks whether it had said so by the time it counted as on.
    async fn is_done_when_on(&self, before: u64) {
        let start = Instant::now();
        let done = |line: &ConsoleLine| line.level != Level::Input && line.text.contains("Done (");
        while !self.lines_since(before).iter().any(done) {
            if start.elapsed() > PATIENCE {
                self.check(false, "a server that counts as on says that it is done");
                return;
            }
            tokio::time::sleep(POLL).await;
        }
        let late = start.elapsed();
        self.check(
            late < Duration::from_millis(500),
            format!(
                "a server counts as on when it is done: it said so {} later",
                seconds(late)
            ),
        );
    }

    /// The number of the last line of the console.
    fn last_line(&self) -> u64 {
        let (lines, _) = self.world.supervisor.console(&self.id);
        lines.last().map_or(0, |line| line.seq)
    }

    fn lines_since(&self, seq: u64) -> Vec<ConsoleLine> {
        let (lines, _) = self.world.supervisor.console(&self.id);
        lines.into_iter().filter(|line| line.seq > seq).collect()
    }

    /// Types a command and waits for a line of the server that holds one of these.
    async fn answer(&self, command: &str, any: &[&str]) -> String {
        let before = self.last_line();
        self.world.supervisor.send(&self.id, command).unwrap();
        let start = Instant::now();
        loop {
            let found = self.lines_since(before).into_iter().find(|line| {
                line.level != Level::Input && any.iter().any(|part| line.text.contains(part))
            });
            if let Some(line) = found {
                return line.text;
            }
            assert!(
                start.elapsed() < PATIENCE,
                "no answer to {command:?}:\n{}",
                self.world.tail(&self.id)
            );
            tokio::time::sleep(POLL).await;
        }
    }

    // ---- The mark in the world

    /// Has the chunk of the mark stay loaded, also after a restart.
    async fn prepare_mark(&self) {
        if self.old {
            // Before 1.13 only the chunks around the spawn point stay, and those
            // are read at a start.
            let told = self.answer("setworldspawn 0 64 0", &["spawn point"]).await;
            self.note(format!("mark: {told:?}, and a restart"));
            self.world.restart(&self.id).await;
        } else {
            let told = self.answer("forceload add 0 0", &["force loaded"]).await;
            self.note(format!("mark: {told:?}"));
        }
    }

    async fn set_mark(&self, block: &str) {
        let told = self
            .answer(
                &format!("setblock {AT} {block}"),
                &[
                    "Changed the block",
                    "Block placed",
                    "Could not set",
                    "Unable to place",
                    "outside of the world",
                    "not loaded",
                ],
            )
            .await;
        self.note(format!("set {block}: {told:?}"));
        assert_eq!(self.mark().await, block);
    }

    /// Which of the two blocks is at the place of the mark.
    async fn mark(&self) -> &'static str {
        let start = Instant::now();
        loop {
            let mut said = Vec::new();
            for block in [THEN, LATER] {
                let command = match self.old {
                    true => format!("testforblock {AT} {block}"),
                    false => format!("execute if block {AT} {block}"),
                };
                let any: &[&str] = match self.old {
                    true => &["Successfully found", "expected", "outside of the world"],
                    false => &["Test passed", "Test failed", "not loaded"],
                };
                let told = self.answer(&command, any).await;
                if told.contains("Test passed") || told.contains("Successfully found") {
                    return block;
                }
                said.push(told);
            }
            if start.elapsed() > Duration::from_secs(20) {
                self.note(format!("neither block is there: {said:?}"));
                return "neither";
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    fn set_motd(&self, motd: &str) {
        let file = properties_file(&self.dir, ServerKind::Vanilla);
        let change = [entry("motd", Value::Text(motd.to_string()))];
        config::save(&self.dir, &file, &change).unwrap();
    }

    fn motd_in_file(&self) -> Value {
        properties(&self.dir)["motd"].clone()
    }

    async fn motd_answered(&self) -> String {
        let (port, _) = self.world.supervisor.listening(&self.id).unwrap();
        status((Ipv4Addr::LOCALHOST, port).into()).await.motd
    }

    // ---- Backups

    /// Notes what was typed and answered, each with its time after `from`.
    fn note_console(&self, lines: &[ConsoleLine], from: SystemTime) {
        for line in lines {
            let after = line.time.duration_since(from).unwrap_or_default();
            let typed = match line.level {
                Level::Input => ">",
                _ => " ",
            };
            self.note(format!(
                "  +{:>6} ms {typed} {}",
                after.as_millis(),
                line.text
            ));
        }
    }

    /// Whether the server itself says that it saves.
    async fn saves(&self, after_what: &str) {
        // The answer to the app's own `save-on` may still be on its way.
        tokio::time::sleep(Duration::from_secs(1)).await;
        let told = self
            .answer("save-on", &["already turned on", "enabled", "Turned on"])
            .await;
        self.check(
            told.contains("already turned on"),
            format!("saving is on after {after_what}: the server says {told:?}"),
        );
        let marked = self.backups.maybe_not_saving();
        self.check(
            marked.is_empty(),
            format!("no server is told as maybe not saving after {after_what}: {marked:?}"),
        );
    }

    fn note_info(&self, what: &str, info: &BackupInfo, took: Duration) {
        self.note(format!(
            "{what} backup {:?} in {}: cause {:?}, {} bytes new, {} in all, {} left out",
            info.id,
            seconds(took),
            info.cause,
            info.new_bytes,
            info.whole_bytes,
            info.left_out
        ));
    }

    async fn try_back_up(&self, tab: Tab) -> mcsm_core::Result<BackupInfo> {
        let start = Instant::now();
        let info = match tab {
            Tab::Auto => match self.backups.auto(&self.id, Cause::Manual).await {
                Ok(Auto::Made(info)) => Ok(info),
                Ok(Auto::Nobody) => panic!("asked for by hand, and yet for nobody"),
                Err(error) => Err(error),
            },
            Tab::Manual => {
                let made = self.backups.manual(&self.id, "진짜 서버").await;
                made.map(|made| made.info)
            }
        };
        match &info {
            Ok(info) => self.note_info(&format!("{tab:?}"), info, start.elapsed()),
            Err(error) => self.note(format!(
                "no {tab:?} backup after {}: {error:?}",
                seconds(start.elapsed())
            )),
        }
        info
    }

    /// A backup for the restoring to put back.
    async fn back_up(&self, tab: Tab) -> BackupInfo {
        if !self.cannot_while_on.load(Ordering::SeqCst) {
            match self.try_back_up(tab).await {
                Ok(info) => return info,
                Err(error) => {
                    self.check(
                        false,
                        format!("a {tab:?} backup of the running server is made: {error:?}"),
                    );
                    self.cannot_while_on.store(true, Ordering::SeqCst);
                }
            }
        }
        self.note("the server is stopped for this backup");
        self.world.stop(&self.id).await;
        let info = self.try_back_up(tab).await.unwrap();
        self.start().await;
        info
    }

    /// Trial 1: a backup of each kind while the server is on.
    async fn backs_up_while_on(&self) {
        for tab in [Tab::Auto, Tab::Manual] {
            let before = self.last_line();
            let from = SystemTime::now();
            let made = self.try_back_up(tab).await;
            if let Err(error) = &made {
                self.cannot_while_on.store(true, Ordering::SeqCst);
                self.check(
                    false,
                    format!("a {tab:?} backup of the running server is made: {error:?}"),
                );
            }
            let lines = self.lines_since(before);
            self.note(format!("the console while {tab:?} was made:"));
            self.note_console(&lines, from);
            let typed: Vec<&str> = lines
                .iter()
                .filter(|line| line.level == Level::Input)
                .map(|line| line.text.as_str())
                .collect();
            self.check(
                typed.len() == 3
                    && typed[0] == "save-off"
                    && typed[1].starts_with("save-all")
                    && typed[2] == "save-on",
                format!("{tab:?} of a running server types {typed:?}"),
            );
            self.check(self.is_on(), format!("it is on after {tab:?}"));
            self.saves(&format!("the {tab:?} backup")).await;
        }
    }

    async fn listed(&self, tab: Tab) -> Vec<BackupInfo> {
        let overview = self.backups.overview(&self.id).await.unwrap();
        match tab {
            Tab::Auto => overview.auto.backups,
            Tab::Manual => overview.manual.backups,
        }
    }

    /// Notes what a server said since `before` that speaks of damage, and all it
    /// warned of.
    fn look_for_damage(&self, before: u64, after_what: &str) {
        let lines = self.lines_since(before);
        let told = |line: &&ConsoleLine| {
            let text = line.text.to_lowercase();
            line.level != Level::Input && DAMAGE.iter().any(|word| text.contains(word))
        };
        let damage: Vec<&str> = lines.iter().filter(told).map(|l| l.text.as_str()).collect();
        for line in &lines {
            if matches!(line.level, Level::Warn | Level::Error) {
                self.note(format!("  warned: {}", line.text));
            }
        }
        self.check(
            damage.is_empty(),
            format!("nothing of damage after {after_what}: {damage:?}"),
        );
    }

    /// Puts a backup back into the running server. `false` if that failed.
    async fn put_back(&self, tab: Tab, backup: &str, what: What) -> bool {
        let start = Instant::now();
        let before = self.last_line();
        let done = self
            .backups
            .restore(&self.id, tab, backup, what, true)
            .await;
        let took = seconds(start.elapsed());
        if let Err(error) = done {
            let jobs = self.backups.jobs().borrow().clone();
            self.note(format!("jobs {jobs:?}"));
            self.check(
                false,
                format!("{tab:?} {what:?} is put back, but after {took}: {error:?}"),
            );
            self.note_console(&self.lines_since(before), SystemTime::now());
            return false;
        }
        self.note(format!("{tab:?} {what:?} put back in {took}"));
        self.check(
            self.state() == RunState::Stopped,
            format!(
                "it is off after the restore and is not started: {:?}",
                self.state()
            ),
        );
        true
    }

    async fn start_and_see(&self, after_what: &str, mark: &str) {
        let before = self.last_line();
        self.start().await;
        let found = self.mark().await;
        self.check(
            found == mark,
            format!("after {after_what} the mark is {found}, to be {mark}"),
        );
        self.look_for_damage(before, after_what);
    }

    /// Trial 2 for the worlds alone, from an automatic backup.
    async fn puts_the_world_back(&self) {
        self.set_mark(THEN).await;
        self.set_motd(MOTD_THEN);
        let backup = self.back_up(Tab::Auto).await;
        self.set_mark(LATER).await;
        self.set_motd(MOTD_LATER);
        std::fs::write(self.dir.join(AFTER), "made after the backup").unwrap();

        if !self.put_back(Tab::Auto, &backup.id, What::World).await {
            self.start().await;
            return;
        }
        self.check(
            self.motd_in_file() == Value::Text(MOTD_LATER.to_string()),
            format!(
                "World keeps the settings: motd is {:?}",
                self.motd_in_file()
            ),
        );
        self.check(self.dir.join(AFTER).exists(), "World keeps other files");
        self.start_and_see("World", THEN).await;
        let answered = self.motd_answered().await;
        self.check(
            answered == MOTD_LATER,
            format!("it answers {answered:?} after World"),
        );

        // The backup that was made just before holds what was changed.
        let listed = self.listed(Tab::Auto).await;
        let Some(before) = listed.iter().find(|one| one.cause == Cause::BeforeRestore) else {
            self.check(
                false,
                "an automatic backup from before the restore is listed",
            );
            return;
        };
        if !self.put_back(Tab::Auto, &before.id, What::World).await {
            self.start().await;
            return;
        }
        self.start_and_see("the World backup from before the restore", LATER)
            .await;
    }

    /// Trial 2 for the whole server.
    async fn puts_all_back(&self) {
        let _ = std::fs::remove_file(self.dir.join(AFTER));
        self.set_mark(THEN).await;
        self.set_motd(MOTD_THEN);
        let backup = self.back_up(Tab::Manual).await;
        self.set_mark(LATER).await;
        self.set_motd(MOTD_LATER);
        std::fs::write(self.dir.join(AFTER), "made after the backup").unwrap();

        if !self.put_back(Tab::Manual, &backup.id, What::Whole).await {
            self.start().await;
            return;
        }
        self.check(
            self.motd_in_file() == Value::Text(MOTD_THEN.to_string()),
            format!(
                "Whole brings the settings back: motd is {:?}",
                self.motd_in_file()
            ),
        );
        self.check(
            !self.dir.join(AFTER).exists(),
            "Whole takes away what came after the backup",
        );
        self.start_and_see("Whole", THEN).await;
        let answered = self.motd_answered().await;
        self.check(
            answered == MOTD_THEN,
            format!("it answers {answered:?} after Whole"),
        );

        let listed = self.listed(Tab::Manual).await;
        let Some(before) = listed.iter().find(|one| one.cause == Cause::BeforeRestore) else {
            self.check(false, "a whole backup from before the restore is listed");
            return;
        };
        if !self.put_back(Tab::Manual, &before.id, What::Whole).await {
            self.start().await;
            return;
        }
        self.check(
            self.motd_in_file() == Value::Text(MOTD_LATER.to_string())
                && self.dir.join(AFTER).exists(),
            "the whole backup from before the restore holds the changed settings and file",
        );
        self.start_and_see("the Whole backup from before the restore", LATER)
            .await;
    }

    // ---- Schedules

    /// Adds a schedule with these steps, runs it now and waits for its end.
    async fn run_schedule(&self, name: &str, steps: Vec<Step>, limit: Duration) -> LastRun {
        let schedule = Schedule {
            id: Schedule::new_id(),
            name: name.to_string(),
            on: true,
            when: When::Daily {
                at: TimeOfDay { hour: 6, minute: 0 },
            },
            steps,
            only_running: true,
            last: None,
        };
        let id = schedule.id.clone();
        let plans = &self.world.ctx.plans;
        plans
            .change(&self.id, |plans| {
                plans.schedules.push(schedule);
                Ok(())
            })
            .unwrap();
        self.schedules.run_now(&self.id, &id).unwrap();
        let start = Instant::now();
        let mut seen = None;
        loop {
            let running = self.schedules.running().borrow().clone();
            let now = running.iter().find(|one| one.schedule_id == id);
            if let Some(now) = now
                && seen != Some(now.step)
            {
                seen = Some(now.step);
                self.note(format!(
                    "  +{} step {} {:?}",
                    seconds(start.elapsed()),
                    now.step,
                    now.doing
                ));
            }
            let kept = plans.get(&self.id).unwrap();
            let last = kept
                .schedules
                .iter()
                .find(|one| one.id == id)
                .and_then(|one| one.last.clone());
            if let Some(last) = last
                && now.is_none()
            {
                self.note(format!(
                    "schedule {name:?} ended {:?} after {}",
                    last.result,
                    seconds(start.elapsed())
                ));
                plans
                    .change(&self.id, |plans| {
                        plans.schedules.retain(|one| one.id != id);
                        Ok(())
                    })
                    .unwrap();
                return last;
            }
            assert!(start.elapsed() < limit, "the schedule does not end");
            tokio::time::sleep(POLL).await;
        }
    }

    /// Trial 3: the template of the daily restart, its wait cut to 5 seconds.
    async fn restarts_by_schedule(&self) {
        let pid = self.world.pid(&self.id);
        let before = self.last_line();
        let from = SystemTime::now();
        let steps = vec![
            Step::Say {
                text: MESSAGE.to_string(),
            },
            Step::Wait { seconds: 5 },
            Step::Power {
                action: Power::Restart,
            },
        ];
        let last = self
            .run_schedule("매일 다시 시작", steps, START_LIMIT)
            .await;
        let lines = self.lines_since(before);
        let told: Vec<ConsoleLine> = lines
            .into_iter()
            .filter(|line| {
                line.level == Level::Input
                    || [MESSAGE, "Stopping", "Done ("]
                        .iter()
                        .any(|part| line.text.contains(part))
            })
            .collect();
        self.note_console(&told, from);
        self.check(
            told.iter()
                .any(|line| line.level != Level::Input && line.text.ends_with(MESSAGE)),
            "the message is in the console",
        );
        self.check(
            last.result == RunResult::Done,
            format!("the result of the restart schedule is {:?}", last.result),
        );
        if self.check(self.is_on(), "the server is on after the schedule") {
            let now = self.world.pid(&self.id);
            self.check(
                now != pid && !is_running(pid),
                format!("with another process: {pid} then, {now} now"),
            );
        }
    }

    // ---- After a crash

    /// Ends the process of the server, which this test started.
    fn end_process(&self) -> u32 {
        let pid = self.world.pid(&self.id);
        assert!(self.world.used.lock().unwrap().0.contains(&pid));
        assert!(image(pid).starts_with(&self.world.common.java_dir));
        let ended = Command::new("taskkill.exe")
            .args(["/F", "/PID", &pid.to_string()])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .unwrap();
        assert!(ended.status.success(), "{ended:?}");
        pid
    }

    fn told(&self) -> Vec<Told> {
        let mut told = self.told.lock().unwrap();
        std::iter::from_fn(|| told.try_recv().ok()).collect()
    }

    /// Trial 4: the server crashes each time it is up again.
    async fn crashes(&self) {
        let store = &self.world.ctx.store;
        let mut settings = store.settings();
        settings.restart_after_crash = true;
        store.save_settings(&settings).unwrap();
        // The schedules have to have seen it up.
        tokio::time::sleep(Duration::from_secs(2)).await;
        self.told();

        for crash in 1..=3 {
            let before = self.last_line();
            let mut state = self.world.supervisor.state(&self.id);
            let run = state.borrow().last_run;
            let start = Instant::now();
            let pid = self.end_process();
            let crashed = tokio::time::timeout(
                PATIENCE,
                state.wait_for(|now| matches!(now.state, RunState::Crashed { .. })),
            );
            let crashed = crashed.await.expect("no crash is seen").unwrap().clone();
            let RunState::Crashed { code, ref report } = crashed.state else {
                unreachable!()
            };
            // Seen to have ended. Its number is soon another program's, and
            // others on this PC run programs named java.exe too.
            self.world.used.lock().unwrap().0.remove(&pid);
            self.note(format!(
                "crash {crash}: process {pid} ended, code {code:?}, report {}",
                report.is_some()
            ));
            if crash < 3 {
                let again =
                    tokio::time::timeout(START_LIMIT, state.wait_for(|now| now.last_run > run));
                if again.await.is_err() {
                    self.check(false, format!("it is started again after crash {crash}"));
                    return;
                }
                self.note(format!("started again {} after", seconds(start.elapsed())));
                self.world.until_running(&self.id).await;
                let now = self.world.pid(&self.id);
                self.check(
                    now != pid,
                    format!("on again after crash {crash}, as process {now}"),
                );
                self.note(format!(
                    "running {} after the crash",
                    seconds(start.elapsed())
                ));
                let told = self.told();
                self.check(
                    told.is_empty(),
                    format!("nothing is told after crash {crash}: {told:?}"),
                );
                tokio::time::sleep(Duration::from_secs(2)).await;
            } else {
                // Much longer than the pause of 10 seconds before a start.
                let again = tokio::time::timeout(
                    Duration::from_secs(30),
                    state.wait_for(|now| now.last_run > run),
                );
                self.check(
                    again.await.is_err() && self.state().is_off(),
                    format!(
                        "it stays off after crash 3: {:?}",
                        self.world.supervisor.state(&self.id).borrow().state
                    ),
                );
                let told = self.told();
                self.check(
                    told == [Told::CrashLoop {
                        server_id: self.id.clone(),
                    }],
                    format!("after crash 3 it is told that it crashes again and again: {told:?}"),
                );
            }
            let lines = self.lines_since(before);
            let supervisor_lines: Vec<&str> = lines
                .iter()
                .filter(|line| matches!(line.level, Level::Error))
                .take(5)
                .map(|line| line.text.as_str())
                .collect();
            self.note(format!("errors in the console: {supervisor_lines:?}"));
        }
    }

    /// Trials 1 to 4.
    async fn all_trials(self) {
        self.world.ctx.store.accept_eula(&self.id).unwrap();
        self.start().await;
        self.note("---- trial 1: backups while on");
        self.backs_up_while_on().await;
        self.note("---- trial 2: restoring");
        self.prepare_mark().await;
        self.puts_the_world_back().await;
        self.puts_all_back().await;
        self.note("---- trial 3: restart by schedule");
        self.restarts_by_schedule().await;
        self.note("---- trial 4: crashes");
        self.crashes().await;
        self.end().await;
    }
}

async fn trials(name: &'static str, kind: ServerKind, game: Option<&'static str>) {
    live(name, false, async move |world| {
        let game = match game {
            Some(game) => game.to_string(),
            None => newest(&world.ctx.http, kind, None).await,
        };
        let rig = Rig::new(world, order(kind, &game, 1024)).await;
        rig.all_trials().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn vanilla_newest() {
    trials("stage2-vanilla", ServerKind::Vanilla, None).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn paper_newest() {
    trials("stage2-paper", ServerKind::Paper, None).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn forge_1_20_1() {
    trials("stage2-forge", ServerKind::Forge, Some("1.20.1")).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn vanilla_1_12_2() {
    trials("stage2-vanilla-1.12.2", ServerKind::Vanilla, Some("1.12.2")).await;
}

/// The files of a region of the chunk at 0, 0, wherever a version keeps them.
fn regions(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut open = vec![dir.to_path_buf()];
    while let Some(folder) = open.pop() {
        for item in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = item.path();
            if path.is_dir() {
                open.push(path);
            } else if path.file_name().is_some_and(|name| name == "r.0.0.mca")
                && path
                    .parent()
                    .is_some_and(|parent| parent.ends_with("region"))
            {
                found.push(path);
            }
        }
    }
    found
}

fn written(files: &[PathBuf]) -> Vec<SystemTime> {
    let time = |file: &PathBuf| std::fs::metadata(file).and_then(|meta| meta.modified());
    files.iter().filter_map(|file| time(file).ok()).collect()
}

/// Trial 5: a Paper server without players saves on its own every 30 seconds, and
/// a schedule backs it up again and again for some minutes.
async fn under_autosave(name: &'static str, game: Option<&'static str>) {
    live(name, false, async move |world| {
        let game = match game {
            Some(game) => game.to_string(),
            None => newest(&world.ctx.http, ServerKind::Paper, None).await,
        };
        let rig = Rig::new(world, order(ServerKind::Paper, &game, 1024)).await;
        let id = rig.id.clone();
        rig.world.ctx.store.accept_eula(&id).unwrap();
        // Its files are made by the first start.
        rig.start().await;
        rig.world.stop(&id).await;

        // So that it saves on its own every 600 ticks, also with nobody there.
        // Where the interval is depends on how old Paper is.
        let places = [
            ("bukkit.yml", "autosave: 6000"),
            ("config/paper-global.yml", "auto-save-interval: 6000"),
            (
                "config/paper-world-defaults.yml",
                "auto-save-interval: 6000",
            ),
        ];
        let mut changed = Vec::new();
        for (name, setting) in places {
            let path = rig.dir.join(name);
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            if text.contains(setting) {
                let often = setting.replace("6000", "600");
                std::fs::write(&path, text.replace(setting, &often)).unwrap();
                changed.push(name);
            }
        }
        assert!(!changed.is_empty(), "where is the autosave interval?");
        rig.note(format!("autosave every 600 ticks, set in {changed:?}"));
        let file = properties_file(&rig.dir, ServerKind::Vanilla);
        if properties(&rig.dir).contains_key("pause-when-empty-seconds") {
            let change = [entry("pause-when-empty-seconds", Value::Int(-1))];
            config::save(&rig.dir, &file, &change).unwrap();
            rig.note("pause-when-empty-seconds set to -1");
        }
        rig.start().await;
        rig.answer("forceload add 0 0 63 63", &["force loaded"])
            .await;

        let fill = |block: &str| format!("fill 0 100 0 63 104 63 {block}");
        rig.answer(&fill("minecraft:stone"), &["filled"]).await;
        let files = regions(&rig.dir);
        let before = written(&files);
        let start = Instant::now();
        while written(&regions(&rig.dir)) == before && start.elapsed() < Duration::from_secs(90) {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let saved = written(&regions(&rig.dir)) != before;
        rig.check(
            saved,
            format!(
                "it saves on its own: a region file changed {} after a fill, with no save command",
                seconds(start.elapsed())
            ),
        );

        const ROUNDS: usize = 10;
        let mut steps = Vec::new();
        for round in 0..ROUNDS {
            let block = ["minecraft:glass", "minecraft:stone"][round % 2];
            steps.push(Step::Command { text: fill(block) });
            steps.push(Step::Backup);
            steps.push(Step::Wait { seconds: 20 });
        }
        let start = Instant::now();
        let before = rig.last_line();
        let last = rig
            .run_schedule("자동 저장 중 백업", steps, Duration::from_secs(12 * 60))
            .await;
        rig.check(
            last.result == RunResult::Done,
            format!(
                "{ROUNDS} backups in {} end {:?}",
                seconds(start.elapsed()),
                last.result
            ),
        );
        if last.result != RunResult::Done {
            // Whether it goes away.
            for attempt in 1..=2 {
                let made = rig.backups.auto(&id, Cause::Manual).await;
                rig.note(format!("backup {attempt} after that: {made:?}"));
            }
        }
        let made = rig.listed(Tab::Auto).await;
        rig.check(
            made.len() >= ROUNDS,
            format!("{} automatic backups are listed", made.len()),
        );
        for info in made.iter().rev() {
            rig.note(format!(
                "  {:?} {} bytes new of {}",
                info.id, info.new_bytes, info.whole_bytes
            ));
        }
        let lines = rig.lines_since(before);
        let count = |part: &str| {
            lines
                .iter()
                .filter(|line| line.level != Level::Input && line.text.contains(part))
                .count()
        };
        rig.note(format!(
            "in the console: {} times saved, {} warnings, {} errors",
            count("Saved the game"),
            lines
                .iter()
                .filter(|line| line.level == Level::Warn)
                .count(),
            lines
                .iter()
                .filter(|line| line.level == Level::Error)
                .count()
        ));
        rig.look_for_damage(before, "the backups");
        rig.saves("the schedule").await;
        let whole = rig.try_back_up(Tab::Manual).await;
        rig.check(
            whole.is_ok(),
            format!(
                "a whole backup after it: {:?}",
                whole.map(|info| info.left_out)
            ),
        );
        rig.saves("a whole backup after it").await;
        rig.end().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn paper_newest_under_autosave() {
    under_autosave("stage2-autosave", None).await;
}

/// The same with a version of before the game's own answers got a word in front.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn paper_1_20_1_under_autosave() {
    under_autosave("stage2-autosave-1.20.1", Some("1.20.1")).await;
}
