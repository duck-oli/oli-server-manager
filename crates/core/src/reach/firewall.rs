//! Whether the firewall of Windows lets friends in to a server, and the rules
//! that let them.
//!
//! Anyone can read the rules, but only an administrator can change them. For
//! that the app starts itself once more, see [`crate::elevated`], Windows asks the
//! user, and `admin` does the one thing and ends. `rules` reads and writes through
//! COM, and `policy` says what the rules come to.

mod admin;
mod place;
mod policy;
mod rules;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use self::admin::Wish;
use self::place::hold_java;
use self::policy::{plan, reckon};
use self::rules::{Java, read, with_com};
use crate::elevated::place::{Held, resolved};
use crate::files::handles::{Identity, identity};
use crate::reach::{Port, PortKey, Proto};
use crate::run::{listeners, program_path, udp_sockets};
use crate::{Error, Result};

pub(crate) use self::admin::answer;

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
    /// The Java or the ports are not those the user was asked about any more, so
    /// nothing was asked of Windows.
    Changed,
    /// Windows refused, or did not answer.
    Failed,
}

impl NotAllowed {
    const ALL: [NotAllowed; 7] = [
        NotAllowed::Managed,
        NotAllowed::AllBlocked,
        NotAllowed::OtherRule,
        NotAllowed::ThisJava,
        NotAllowed::JavaPlace,
        NotAllowed::Changed,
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
            NotAllowed::Changed => 16,
        }
    }

    fn of_code(code: i32) -> NotAllowed {
        let known = NotAllowed::ALL.into_iter().find(|why| why.code() == code);
        known.unwrap_or(NotAllowed::Failed)
    }
}

/// What the user sees and agrees to: this very `java.exe` and these ports. What is
/// done is held to it, so that nothing else is let in that came up meanwhile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    /// Where the file really is, or as it was given if that cannot be told.
    java: PathBuf,
    /// Which file it is, if that can be told.
    file: Option<Identity>,
    ports: Vec<PortKey>,
}

impl Asked {
    /// Of this Java, and of those of `ports` that are to be open. Looks at the file.
    pub fn of(java: &Path, ports: &[Port]) -> Asked {
        let real = resolved(java).and_then(|path| Some((identity(&path).ok()?, path)));
        let (file, java) = real.map_or((None, java.to_path_buf()), |(id, path)| (Some(id), path));
        Asked {
            java,
            file,
            ports: keys(ports),
        }
    }

    /// The ports that are to be open, each once.
    pub fn ports(&self) -> &[PortKey] {
        &self.ports
    }

    /// Whether both are about the same `java.exe`.
    pub fn is_same_java(&self, other: &Asked) -> bool {
        self.java == other.java && self.file == other.file
    }

    fn java(&self) -> Option<Java> {
        let (path, id) = (self.java.clone(), self.file?);
        Some(Java { path, id })
    }

    /// The `java.exe`, held so that it stays this one.
    fn hold(&self) -> Result<(Java, Held)> {
        let java = self.java().ok_or(Error::Firewall(NotAllowed::JavaPlace))?;
        let held = hold_same(&java).map_err(Error::Firewall)?;
        Ok((java, held))
    }

    /// Whether `file` is this very `java.exe`, as far as that can be told.
    pub fn is_program(&self, file: &Path) -> bool {
        self.java().is_some_and(|java| {
            file.to_str().is_some_and(|file| java.is_at(file))
                || identity(file).is_ok_and(|id| id == java.id)
        })
    }

    /// Whether a program that is known to be this very `java.exe` listens at `port`
    /// now. Only what Windows says counts: what the files of a server say can be for
    /// its next start. Not for the thread that draws.
    pub fn listens_at(&self, port: PortKey) -> bool {
        let bound = match port.proto {
            Proto::Tcp => listeners(),
            Proto::Udp => udp_sockets(),
        };
        self.is_among(port.number, &bound, program_path)
    }

    /// [`listens_at`](Asked::listens_at), with what Windows says.
    fn is_among(
        &self,
        number: u16,
        bound: &[(SocketAddr, u32)],
        file_of: impl Fn(u32) -> Option<PathBuf>,
    ) -> bool {
        // One of which it cannot be told is none of the user's own programs, as a
        // server is.
        let mut there = bound.iter().filter(|(at, _)| at.port() == number);
        there.any(|(_, pid)| file_of(*pid).is_some_and(|file| self.is_program(&file)))
    }
}

/// Holds the file of `java`, if it is still that one.
fn hold_same(java: &Java) -> Result<Held, NotAllowed> {
    let held = hold_java(&java.path).ok_or(NotAllowed::JavaPlace)?;
    (held.id == java.id)
        .then_some(held)
        .ok_or(NotAllowed::Changed)
}

/// What the rules come to for a `java.exe`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Look {
    /// Whether friends get through to all ports that are to be open.
    pub wall: Wall,
    /// The ports that a rule of the app's own lets in, which is on.
    pub ours: Vec<PortKey>,
}

/// Whether friends get through the firewall of Windows to the ports, on the kinds of
/// network that are on now, and which rules of the app's there are. Needs no rights.
/// Not for the thread that draws: it reads some hundred rules.
pub fn look(asked: &Asked) -> Look {
    let unknown = Look {
        wall: Wall::Unknown,
        ours: Vec::new(),
    };
    let Some(java) = asked.java() else {
        return unknown;
    };
    // The rules themselves stay in there: they end before COM does.
    let policy = with_com(|| match read(&java) {
        Ok(firewall) => Ok(firewall.policy),
        Err(_) => Err(NotAllowed::Failed),
    });
    policy.map_or(unknown, |policy| Look {
        wall: reckon(&policy, &asked.ports),
        ours: policy.ours(),
    })
}

/// Lets the `java.exe` of `asked` be reached at its ports, and at no others.
/// Windows asks the user for administrator rights, unless all is in place
/// already, and this waits for the end of it: not for the thread that draws.
///
/// A rule that blocks this `java.exe` is switched off only with `over_block`, which
/// the user is asked about first. Without it such a rule is
/// [`NotAllowed::ThisJava`]. No rule of anybody else is deleted.
/// `Error::Cancelled` if the user said no to Windows.
///
/// The same run takes away the app's own rules for this `java.exe` that nobody needs
/// any more: `needless` says which of the ports it is given. That one of them stays
/// is no error.
///
/// `owner` is the window the question of Windows comes in front of, the handle of
/// which Windows asks for; without one it may only blink in the task bar.
///
/// What Windows starts is the file this app itself runs from, as
/// [`note_app`](crate::elevated::note_app) saw it first. Without that, or with
/// another file in its place, nothing is asked and it is [`NotAllowed::Failed`].
/// What remains is that a program of the user can have exchanged the file before
/// the app was started, as with every app that is installed for one user.
pub fn allow(
    asked: &Asked,
    needless: impl FnOnce(&[PortKey]) -> Vec<PortKey>,
    over_block: bool,
    owner: Option<isize>,
) -> Result<()> {
    if asked.ports.is_empty() {
        return Ok(());
    }
    if asked.ports.len() > admin::MAX_PORTS {
        return Err(Error::Firewall(NotAllowed::Failed));
    }
    // All of this is looked at again with administrator rights. Here it saves the
    // user a question of Windows that would lead nowhere. The file is held until the
    // end, so that the rules are for the one that was asked about.
    let (java, _held) = asked.hold()?;
    let planned = with_com(|| {
        let policy = read(&java).map_err(|_| NotAllowed::Failed)?.policy;
        Ok((plan(&policy, &asked.ports, over_block)?, policy.ours()))
    });
    let (steps, ours) = planned.map_err(Error::Firewall)?;
    if steps.is_empty() {
        return Ok(());
    }
    let mut close = needless(&ours);
    // Never one that is to be let in.
    close.retain(|port| !asked.ports.contains(port));
    close.truncate(admin::MAX_PORTS);
    let what = Wish::Open {
        ports: asked.ports.clone(),
        over_block,
        close,
    };
    admin::run(&java, &what, owner)
}

/// Takes away the app's own rules that let the `java.exe` of `asked` be reached at
/// `port`. Windows asks the user as for [`allow`], unless there is none.
pub fn close(asked: &Asked, port: PortKey, owner: Option<isize>) -> Result<()> {
    let (java, _held) = asked.hold()?;
    let ours = with_com(|| match read(&java) {
        Ok(firewall) => Ok(firewall.policy.ours()),
        Err(_) => Err(NotAllowed::Failed),
    });
    if !ours.map_err(Error::Firewall)?.contains(&port) {
        return Ok(());
    }
    admin::run(&java, &Wish::Close(port), owner)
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

#[cfg(test)]
mod tests {
    use super::place::tests::java_in;
    use super::*;
    use crate::reach::What;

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
        assert_eq!(Asked::of(Path::new(""), &ports).ports(), [one]);
    }

    #[test]
    fn only_a_listener_known_to_be_this_java_counts() {
        let temp = tempfile::tempdir().unwrap();
        let java = java_in(temp.path());
        let other = java.with_file_name("other.exe");
        std::fs::write(&other, "").unwrap();
        let asked = Asked::of(&java, &[]);
        let bound = [("0.0.0.0:8100".parse().unwrap(), 7)];
        let by = |file: Option<&Path>| {
            let file = file.map(Path::to_path_buf);
            asked.is_among(8100, &bound, |_| file.clone())
        };
        assert!(by(Some(&java)));
        assert!(!by(Some(&other)));
        // Windows does not tell, as of its own services.
        assert!(!by(None));
        assert!(!asked.is_among(8101, &bound, |_| Some(java.clone())));
    }

    #[test]
    fn what_was_asked_holds_for_the_very_file_and_no_other() {
        let temp = tempfile::tempdir().unwrap();
        let java = java_in(temp.path());
        let asked = Asked::of(&java, &[]);
        assert_eq!(asked, Asked::of(&java, &[]));
        {
            // The run with rights holds it too, meanwhile.
            let (this, _held) = asked.hold().unwrap();
            assert!(hold_same(&this).is_ok());
        }
        let this = asked.java().unwrap();
        // Another file in its place.
        std::fs::rename(&java, java.with_file_name("before.exe")).unwrap();
        std::fs::write(&java, "").unwrap();
        assert!(!asked.is_same_java(&Asked::of(&java, &[])));
        assert_eq!(hold_same(&this).err(), Some(NotAllowed::Changed));
        let changed = asked.hold().map(|_| ());
        assert!(
            matches!(changed, Err(Error::Firewall(NotAllowed::Changed))),
            "{changed:?}"
        );
    }
}
