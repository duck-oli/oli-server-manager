//! Starting a server again that crashed, if the user wants that.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::run::{Kind, Lane, start_kind};
use super::{Schedules, Told};
use crate::Error;
use crate::run::{RunSnapshot, RunState, StartError};

/// How long after a crash the server is started.
const PAUSE: Duration = Duration::from_secs(10);
/// A server that crashes `TOO_OFTEN` times within `WINDOW` is left off.
const WINDOW: Duration = Duration::from_secs(10 * 60);
const TOO_OFTEN: usize = 3;

impl Schedules {
    /// Looks after one server until it is `gone` from the list.
    pub(super) async fn look_after(
        self: Arc<Self>,
        id: String,
        lane: Arc<Lane>,
        gone: CancellationToken,
    ) {
        gone.run_until_cancelled(self.answer_crashes(&id, &lane))
            .await;
    }

    async fn answer_crashes(&self, id: &str, lane: &Arc<Lane>) {
        let mut state = self.hands.state(id);
        // The run that was seen to be up and that no one told to stop, and how often
        // the user had told the server to stop by then.
        let mut up = None;
        let mut crashes = VecDeque::new();
        loop {
            let now = state.borrow_and_update().clone();
            up = match now.state {
                RunState::Running { .. } => {
                    let before = up.filter(|(run, _)| Some(*run) == now.run);
                    before.or_else(|| now.run.map(|run| (run, self.hands.stops(id))))
                }
                RunState::Crashed { .. }
                    if let Some((crashed, stops)) = up
                        && now.last_run == Some(crashed)
                        && !now.asked =>
                {
                    let at = self.clock.now();
                    crashes.retain(|crash| is_near(*crash, at));
                    crashes.push_back(at);
                    if !self.wants_revival() {
                        None
                    } else if crashes.len() >= TOO_OFTEN {
                        tracing::warn!(server = %id, "crashes again and again");
                        self.tell(Told::CrashLoop {
                            server_id: id.to_string(),
                        });
                        None
                    } else {
                        up = self.revive(id, (crashed, stops), lane, &mut state).await;
                        continue;
                    }
                }
                _ => None,
            };
            if state.changed().await.is_err() {
                return;
            }
        }
    }

    /// Starts the server in a while, unless something becomes of it before. Gives
    /// the run that is up then, like `crashed` with the stops of the user before it.
    async fn revive(
        &self,
        id: &str,
        (crashed, stops): (u64, u64),
        lane: &Arc<Lane>,
        state: &mut watch::Receiver<RunSnapshot>,
    ) -> Option<(u64, u64)> {
        let _reviving = Reviving::new(&self.reviving);
        let turns = async {
            self.pass(PAUSE, |_| {}).await;
            let turn = lane.place(self.number(), Kind::Start).turn().await;
            let starts = turn.resting(self.start_turn()).await;
            (turn, starts)
        };
        // Whatever becomes of the server while it waits, it is as it was after
        // the crash when its turn has come.
        let (_turn, starts) = tokio::select! {
            biased;
            _ = state.changed() => return None,
            turns = turns => turns,
        };
        if !self.wants_revival() {
            return None;
        }
        let _lease = self.lease(starts, id);
        match self.hands.start_after_crash(id, crashed, stops).await {
            // The run of now may be one the user has started since: it is looked at anew.
            Ok(()) if self.hands.stops(id) != stops => None,
            // It can crash again before anyone looks.
            Ok(()) => state.borrow().last_run.map(|run| (run, stops)),
            // By the user, somewhere else in the app.
            Err(StartError::Other(Error::Cancelled | Error::AlreadyRunning(_))) => None,
            Err(error) => {
                let kind = start_kind(&error);
                tracing::warn!(server = %id, kind, "not started after a crash");
                self.tell(Told::NotRevived {
                    server_id: id.to_string(),
                    kind,
                });
                None
            }
        }
    }

    /// Whether a start after a crash is still to come or under way.
    pub fn is_reviving(&self) -> bool {
        self.reviving.load(Ordering::SeqCst) > 0
    }

    fn wants_revival(&self) -> bool {
        (self.settings)().restart_after_crash
    }
}

/// Counts a start after a crash until it is over, however that comes.
struct Reviving<'a>(&'a AtomicUsize);

impl Reviving<'_> {
    fn new(count: &AtomicUsize) -> Reviving<'_> {
        count.fetch_add(1, Ordering::SeqCst);
        Reviving(count)
    }
}

impl Drop for Reviving<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Whether a crash was less than `WINDOW` ago. The clock can have been set back.
fn is_near(crash: SystemTime, now: SystemTime) -> bool {
    let apart = match now.duration_since(crash) {
        Ok(apart) => apart,
        Err(ahead) => ahead.duration(),
    };
    apart < WINDOW
}
