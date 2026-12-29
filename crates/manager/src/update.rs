//! Puts a new version of the app in place once this one is over, and brings this
//! one back if the new one does not come up: as `mcsm_core::handover` does it, with
//! what is the manager's own.

use mcsm_core::{
    APP_ID, handover,
    update::{Places, Release},
};

pub use mcsm_core::handover::{Became, Origin, came_up_well};

use crate::{AppModel, autostart, single::Guard};

/// What is to be put in place once the app is over.
#[derive(Debug, Clone)]
pub struct Exchange {
    pub places: Places,
    pub release: Release,
}

/// What is still to be done once the app is over.
#[derive(Debug, Clone)]
pub enum After {
    Exchange(Exchange),
    /// It is started again, such as with other folders.
    Restart,
}

impl After {
    /// `guard` is that of the only instance.
    pub fn go(&self, guard: Guard) {
        match self {
            After::Exchange(of) => {
                exchange(of, guard);
            }
            After::Restart => {
                drop(guard);
                if let Ok(exe) = std::env::current_exe() {
                    handover::start(&Places::of(&exe), &[]);
                }
            }
        }
    }
}

/// Puts the new version in place and starts it, see [`handover::exchange`].
/// `guard` is that of the only instance. Only for when this one has let go of the
/// servers: the two must not manage the same ones.
pub fn exchange(of: &Exchange, guard: Guard) -> Became {
    handover::exchange(&of.places, &of.release, guard, APP_ID, &[])
}

/// Takes back a version that did not come up, where that could not be done then.
/// `guard` is that of this process, which `in_tray` says was started into the
/// tray. `None` once the one before is in place and started: this one has to end
/// then.
pub fn take_back_late(places: &Places, in_tray: bool, guard: Guard) -> Option<Guard> {
    handover::take_back_late(places, passed_back(in_tray), guard)
}

/// What the version before is given when it is brought back late.
fn passed_back(in_tray: bool) -> &'static [&'static str] {
    if in_tray { &[autostart::TRAY] } else { &[] }
}

/// Whether this start of the app has come up: the servers and the settings are
/// read, and there is a window. Where it began in the notification area there may
/// be none for days, and it has come up without. That goes by how it did begin,
/// not by what was asked for: without an icon a window is opened after all.
pub fn has_come_up(model: &AppModel) -> bool {
    (model.is_hidden() || model.window().is_some()) && model.loaded() && model.settings().is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_before_is_brought_back_into_the_tray_where_this_one_was_started_there() {
        for in_tray in [false, true] {
            let args = ["--update-failed"].iter().chain(passed_back(in_tray));
            let args = args.map(ToString::to_string);
            assert_eq!(Origin::of(args.clone()), Origin::Failed);
            assert_eq!(crate::autostart::in_tray(args), in_tray);
        }
    }
}
