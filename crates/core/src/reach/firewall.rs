//! Whether the firewall of Windows lets friends in to a server, and the rules
//! that let them.
//!
//! Anyone can read the rules, but only an administrator can change them. For
//! that the app starts itself once more, Windows asks the user, and [`answer`]
//! does the one thing and ends: see `admin`. `rules` reads and writes through COM,
//! and `policy` says what the rules come to.

mod admin;
mod place;
mod policy;
mod rules;

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use self::place::{hold_java, resolved};
use self::policy::{plan, reckon};
use self::rules::{Java, read, with_com};
use crate::files::handles::identity;
use crate::reach::{Port, PortKey};
use crate::{Error, Result};

pub use self::admin::{answer, note_app};

/// What the firewall of Windows does with friends who want in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wall {
    Open,
    Blocked {
        /// A rule blocks just this `java.exe`, as Windows makes one when its
        /// question at the first start is cancelled. It has to be switched off for
        /// friends to come in, which the user is asked about first.
        by_rule: bool,
    },
    /// It cannot be told.
    Unknown,
}

/// Why no rules were put in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotAllowed {
    /// A company or a school decides about the firewall of this PC.
    Managed,
    /// The firewall is set to let nobody in, whatever the rules say.
    AllBlocked,
    /// A rule that is not about this `java.exe` alone blocks a port. It is not
    /// the app's to switch off.
    OtherRule,
    /// A rule blocks this `java.exe`, and switching it off was not asked for.
    ThisJava,
    /// The `java.exe` is where no rule can be made for it: not on a drive of this
    /// PC, or in a folder with a `%` in its name, which a rule reads otherwise.
    JavaPlace,
    /// Windows refused, or did not answer.
    Failed,
}

impl NotAllowed {
    const ALL: [NotAllowed; 6] = [
        NotAllowed::Managed,
        NotAllowed::AllBlocked,
        NotAllowed::OtherRule,
        NotAllowed::ThisJava,
        NotAllowed::JavaPlace,
        NotAllowed::Failed,
    ];

    /// What the run with administrator rights ends with. Apart from 1 and 101,
    /// with which a program ends that broke.
    fn code(self) -> i32 {
        match self {
            NotAllowed::Managed => 10,
            NotAllowed::AllBlocked => 11,
            NotAllowed::OtherRule => 12,
            NotAllowed::ThisJava => 13,
            NotAllowed::JavaPlace => 14,
            NotAllowed::Failed => 15,
        }
    }

    fn of_code(code: i32) -> NotAllowed {
        let known = NotAllowed::ALL.into_iter().find(|why| why.code() == code);
        known.unwrap_or(NotAllowed::Failed)
    }
}

/// Whether friends get through the firewall of Windows to the ports of `ports`
/// that are to be open, on the kinds of network that are on now. Needs no rights.
/// Not for the thread that draws: it reads some hundred rules.
pub fn look(java: &Path, ports: &[Port]) -> Wall {
    let java = resolved(java).and_then(|path| {
        let id = identity(&path).ok()?;
        Some(Java { path, id })
    });
    let Some(java) = java else {
        return Wall::Unknown;
    };
    // The rules themselves stay in there: they end before COM does.
    let policy = with_com(|| match read(&java) {
        Ok(firewall) => Ok(firewall.policy),
        Err(_) => Err(NotAllowed::Failed),
    });
    policy.map_or(Wall::Unknown, |policy| reckon(&policy, &keys(ports)))
}

/// Lets this `java.exe` be reached at the ports of `ports` that are to be open.
/// Windows asks the user for administrator rights, unless all is in place
/// already, and this waits for the end of it: not for the thread that draws.
///
/// A rule that blocks this `java.exe` is switched off only with `over_block`, which
/// the user is asked about first. Without it such a rule is
/// [`NotAllowed::ThisJava`]. No rule that was there is deleted.
/// `Error::Cancelled` if the user said no to Windows.
///
/// `owner` is the window the question of Windows comes in front of, the handle of
/// which Windows asks for; without one it may only blink in the task bar.
///
/// What Windows starts is the file this app itself runs from, as [`note_app`] saw it
/// first. Without that, or with another file in its place, nothing is asked and it
/// is [`NotAllowed::Failed`]. What remains is that a program of the user can have
/// exchanged the file before the app was started, as with every app that is
/// installed for one user.
pub fn allow(java: &Path, ports: &[Port], over_block: bool, owner: Option<isize>) -> Result<()> {
    let ports = keys(ports);
    if ports.is_empty() {
        return Ok(());
    }
    if ports.len() > admin::MAX_PORTS {
        return Err(Error::Firewall(NotAllowed::Failed));
    }
    // All of this is looked at again with administrator rights. Here it saves the
    // user a question of Windows that would lead nowhere.
    let place = || Error::Firewall(NotAllowed::JavaPlace);
    let path = resolved(java).ok_or_else(place)?;
    let id = hold_java(&path).ok_or_else(place)?.id;
    let java = Java { path, id };
    let steps = with_com(|| {
        let firewall = read(&java).map_err(|_| NotAllowed::Failed)?;
        plan(&firewall.policy, &ports, over_block)
    });
    if steps.map_err(Error::Firewall)?.is_empty() {
        return Ok(());
    }
    let java = java.path.to_str().ok_or_else(place)?;
    admin::run(java, &ports, over_block, owner)
}

/// The ports that are to be open, each once.
fn keys(ports: &[Port]) -> Vec<PortKey> {
    let mut keys = Vec::new();
    for port in ports.iter().filter(|port| port.open) {
        let key = PortKey {
            number: port.number,
            proto: port.proto,
        };
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reach::{Proto, What};

    #[test]
    fn only_ports_that_are_to_be_open_count_and_each_once() {
        let port = |number, open| Port {
            what: What::Own,
            name: String::new(),
            number,
            proto: Proto::Tcp,
            open,
        };
        let ports = [port(1, true), port(2, false), port(1, true)];
        let one = PortKey {
            number: 1,
            proto: Proto::Tcp,
        };
        assert_eq!(keys(&ports), [one]);
    }
}
