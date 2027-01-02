//! The managers the launcher knows, kept in `state\servers.json`: the link of
//! each, which holds its secret, and what was last told of its servers, so that
//! the list is there before the connection is.

use std::{
    collections::HashSet,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use mcsm_core::store::{read_up_to, write_atomic};
use mcsm_link::{Invite, Kind, ServerCard, State, Told, VERSION};
use serde::{Deserialize, Serialize};

use crate::{Error, Result, paths::Paths};

/// How many managers are kept.
pub const MAX_MANAGERS: usize = 50;
/// The longest the file can be: every manager with every server it may tell of.
const MAX_FILE: u64 = 16 << 20;
pub(crate) const FILE: &str = "servers.json";
/// The shape of the file.
const SHAPE: u32 = 1;

/// What was told of a server that is worth keeping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Known {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub game: String,
}

/// A manager and what is kept of it. The secret in `invite` is never shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    pub invite: Invite,
    pub servers: Vec<Known>,
}

#[derive(Debug)]
pub struct Servers {
    file: PathBuf,
    managers: Vec<Kept>,
    set_aside: bool,
    closed: bool,
}

/// The file, as it is written.
#[derive(Serialize, Deserialize)]
struct Stored {
    version: u32,
    managers: Vec<StoredManager>,
}

#[derive(Serialize, Deserialize)]
struct StoredManager {
    link: String,
    servers: Vec<Known>,
}

impl From<&ServerCard> for Known {
    fn from(card: &ServerCard) -> Known {
        Known {
            id: card.id.clone(),
            name: card.name.clone(),
            kind: card.kind,
            game: card.game.clone(),
        }
    }
}

impl Servers {
    /// Reads the list. One that cannot be read as such is put aside beside it,
    /// and the list begins anew: [`Servers::set_aside`] then tells.
    pub fn open(paths: &Paths) -> Result<Servers> {
        let file = paths.state.join(FILE);
        // It holds the secrets of the links.
        mcsm_core::rights::keep_closed(&file)?;
        let read = match read_up_to(&file, MAX_FILE) {
            Ok(bytes) => Some(parse(&bytes)),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) if error.kind() == ErrorKind::FileTooLarge => Some(None),
            Err(error) => return Err(failed(&file)(error)),
        };
        let set_aside = matches!(read, Some(None));
        if set_aside {
            put_aside(&file)?;
        }
        Ok(Servers {
            file,
            managers: read.flatten().unwrap_or_default(),
            set_aside,
            closed: false,
        })
    }

    /// Adds the manager of a link. For one that is kept already only the secret is
    /// changed.
    pub fn add(&mut self, invite: Invite) -> Result<()> {
        let mut next = self.managers.clone();
        match next.iter().position(|kept| kept.invite.host == invite.host) {
            Some(at) => next[at].invite = invite,
            None if next.len() >= MAX_MANAGERS => return Err(Error::TooMany),
            None => next.push(Kept {
                invite,
                servers: Vec::new(),
            }),
        }
        self.change(next)
    }

    /// Forgets the manager. Its games stay.
    pub fn remove(&mut self, host: [u8; 32]) -> Result<()> {
        let mut next = self.managers.clone();
        next.retain(|kept| kept.invite.host != host);
        self.change(next)
    }

    /// In the order they were added.
    pub fn all(&self) -> &[Kept] {
        &self.managers
    }

    /// Keeps what a manager told of its servers. Nothing for one that is not kept.
    pub fn keep(&mut self, host: [u8; 32], told: &[ServerCard]) -> Result<()> {
        let mut next = self.managers.clone();
        if let Some(kept) = next.iter_mut().find(|kept| kept.invite.host == host) {
            kept.servers = told.iter().map(Known::from).collect();
        }
        self.change(next)
    }

    /// Takes no change any more. Whoever holds the list to call this has waited
    /// for the write that was being made.
    pub fn close(&mut self) {
        self.closed = true;
    }

    /// Whether the list that was there could not be read.
    pub fn set_aside(&self) -> bool {
        self.set_aside
    }

    /// Writes the new list, which is taken only if that worked.
    fn change(&mut self, next: Vec<Kept>) -> Result<()> {
        if self.closed {
            return Err(Error::Closed);
        }
        if next == self.managers {
            return Ok(());
        }
        let stored = Stored {
            version: SHAPE,
            managers: next
                .iter()
                .map(|kept| StoredManager {
                    link: kept.invite.link(),
                    servers: kept.servers.clone(),
                })
                .collect(),
        };
        let text = serde_json::to_vec(&stored).map_err(|_| Error::NotWritten)?;
        write_atomic(&self.file, &text)?;
        self.managers = next;
        Ok(())
    }
}

fn failed(file: &Path) -> impl Fn(std::io::Error) -> Error {
    |source| {
        let path = file.to_path_buf();
        Error::Core(mcsm_core::Error::Io { path, source })
    }
}

/// `None` for what is not a list this launcher writes.
fn parse(bytes: &[u8]) -> Option<Vec<Kept>> {
    let stored: Stored = serde_json::from_slice(bytes).ok()?;
    if stored.version != SHAPE || stored.managers.len() > MAX_MANAGERS {
        return None;
    }
    let mut hosts = HashSet::new();
    let managers = stored.managers.into_iter().map(|one| {
        let invite = Invite::read(&one.link)?;
        let new = hosts.insert(invite.host);
        (new && is_sound(&one.servers)).then_some(Kept {
            invite,
            servers: one.servers,
        })
    });
    managers.collect()
}

/// Held to the rules of what a manager may tell, by which an id is also the name
/// of a folder of its own.
fn is_sound(servers: &[Known]) -> bool {
    let cards = servers.iter().map(|known| ServerCard {
        id: known.id.clone(),
        name: known.name.clone(),
        kind: known.kind,
        game: known.game.clone(),
        loader: None,
        state: State::Off,
        online: 0,
        address: None,
        forward: None,
        ports: Vec::new(),
        list: 0,
        let_in: None,
        max: 0,
    });
    let told = Told {
        version: VERSION,
        servers: cards.collect(),
        left_out: 0,
        sees: false,
    };
    told.frame().is_ok()
}

/// Moves a file that cannot be read to a name beside it that is free, so that
/// nothing of it is lost.
pub(crate) fn put_aside(file: &Path) -> Result<()> {
    let stem = file.file_stem().unwrap_or_default().to_string_lossy();
    let extension = match file.extension() {
        Some(extension) => format!(".{}", extension.to_string_lossy()),
        None => String::new(),
    };
    for number in 1..1000 {
        let aside = file.with_file_name(format!("{stem}.broken-{number}{extension}"));
        if aside.try_exists().map_err(failed(&aside))? {
            continue;
        }
        return fs::rename(file, aside).map_err(failed(file));
    }
    Err(failed(file)(ErrorKind::AlreadyExists.into()))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;

    use mcsm_link::{Secret, State};

    pub(crate) fn invite(host: u8, secret: u8) -> Invite {
        Invite {
            host: [host; 32],
            secret: Secret::new([secret; 32]),
        }
    }

    pub(crate) fn card(id: &str, name: &str) -> ServerCard {
        ServerCard {
            id: id.into(),
            name: name.into(),
            kind: Kind::Fabric,
            game: "26.4.1".into(),
            loader: None,
            state: State::On,
            online: 3,
            address: None,
            forward: None,
            ports: Vec::new(),
            list: 1,
            let_in: None,
            max: 0,
        }
    }

    fn folder() -> (tempfile::TempDir, Paths) {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::under(temp.path());
        paths.make().unwrap();
        (temp, paths)
    }

    fn hosts(servers: &Servers) -> Vec<u8> {
        servers
            .all()
            .iter()
            .map(|kept| kept.invite.host[0])
            .collect()
    }

    fn named(servers: &Servers) -> Vec<&str> {
        let all = servers.all().iter().flat_map(|kept| &kept.servers);
        all.map(|known| known.name.as_str()).collect()
    }

    /// The names of what lies beside the list.
    fn beside(paths: &Paths) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(&paths.state)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_link_adds_a_manager_which_is_there_the_next_time() {
        let (_temp, paths) = folder();
        let mut servers = Servers::open(&paths).unwrap();
        assert!(servers.all().is_empty() && !servers.set_aside());
        servers.add(invite(1, 10)).unwrap();
        servers.add(invite(2, 20)).unwrap();
        let again = Servers::open(&paths).unwrap();
        assert_eq!(again.all(), servers.all());
        assert_eq!(hosts(&again), [1, 2]);
        assert_eq!(again.all()[0].invite, invite(1, 10));
        assert!(!again.set_aside());
        // And nothing else is left in the folder.
        assert_eq!(beside(&paths), [FILE]);
    }

    #[test]
    fn a_new_link_of_the_same_manager_changes_only_the_secret() {
        let (_temp, paths) = folder();
        let mut servers = Servers::open(&paths).unwrap();
        servers.add(invite(1, 10)).unwrap();
        servers.add(invite(2, 20)).unwrap();
        servers.keep([1; 32], &[card("a", "참나무 마을")]).unwrap();
        servers.add(invite(1, 11)).unwrap();
        let again = Servers::open(&paths).unwrap();
        assert_eq!(hosts(&again), [1, 2]);
        assert_eq!(again.all()[0].invite, invite(1, 11));
        assert_eq!(named(&again), ["참나무 마을"]);
    }

    #[test]
    fn a_manager_that_is_removed_takes_nothing_of_the_others() {
        let (_temp, paths) = folder();
        let mut servers = Servers::open(&paths).unwrap();
        servers.add(invite(1, 10)).unwrap();
        servers.add(invite(2, 20)).unwrap();
        servers.remove([1; 32]).unwrap();
        servers.remove([9; 32]).unwrap();
        assert_eq!(hosts(&servers), [2]);
        assert_eq!(hosts(&Servers::open(&paths).unwrap()), [2]);
    }

    #[test]
    fn what_was_told_is_kept_with_its_manager() {
        let (_temp, paths) = folder();
        let mut servers = Servers::open(&paths).unwrap();
        servers.add(invite(1, 10)).unwrap();
        let told = [card("a", "참나무 마을"), card("b", "모드 실험실")];
        servers.keep([1; 32], &told).unwrap();
        // A manager that is not kept tells nothing that is kept.
        servers.keep([2; 32], &told).unwrap();
        let again = Servers::open(&paths).unwrap();
        assert_eq!(hosts(&again), [1]);
        assert_eq!(named(&again), ["참나무 마을", "모드 실험실"]);
        let first = &again.all()[0].servers[0];
        assert_eq!(
            (first.id.as_str(), first.kind, first.game.as_str()),
            ("a", Kind::Fabric, "26.4.1")
        );
        // Who is on the server comes and goes: nothing is written for that.
        let file = paths.state.join(FILE);
        fs::write(&file, "as it was").unwrap();
        let mut quieter = told.clone();
        quieter[0].online = 0;
        quieter[0].state = State::Off;
        servers.keep([1; 32], &quieter).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "as it was");
    }

    #[test]
    fn a_list_that_cannot_be_read_is_put_aside_and_told() {
        let (_temp, paths) = folder();
        let file = paths.state.join(FILE);
        for (round, broken) in ["", "{", "[1, 2]", r#"{"version": 99, "managers": []}"#]
            .into_iter()
            .enumerate()
        {
            fs::write(&file, broken).unwrap();
            let servers = Servers::open(&paths).unwrap();
            assert!(servers.set_aside(), "{broken}");
            assert!(servers.all().is_empty(), "{broken}");
            // Kept as it was, beside those put aside before, and not overwritten.
            let kept = beside(&paths);
            assert_eq!(kept.len(), round + 1, "{kept:?}");
            let contents: Vec<_> = kept
                .iter()
                .map(|name| fs::read_to_string(paths.state.join(name)).unwrap())
                .collect();
            assert!(contents.iter().any(|one| one == broken), "{contents:?}");
        }
        let mut servers = Servers::open(&paths).unwrap();
        assert!(!servers.set_aside());
        servers.add(invite(1, 10)).unwrap();
        assert_eq!(beside(&paths).len(), 5);
    }

    #[test]
    fn what_could_do_harm_is_not_taken_from_the_file() {
        let link = invite(1, 10).link();
        let file = |servers: &str| {
            format!(r#"{{"version":1,"managers":[{{"link":"{link}","servers":[{servers}]}}]}}"#)
        };
        let server = |id: &str, name: &str, game: &str| {
            format!(r#"{{"id":"{id}","name":"{name}","kind":"fabric","game":"{game}"}}"#)
        };
        let long = "가".repeat(mcsm_link::MAX_NAME + 1);
        let many = vec![server("a", "a", "1"); mcsm_link::MAX_SERVERS + 1].join(",");
        for broken in [
            file(&server("..\\\\x", "a", "26.4.1")),
            file(&server("con", "a", "26.4.1")),
            file(&server("a", &long, "26.4.1")),
            file(&server("a", "a\\nb", "26.4.1")),
            file(&server("a", "a", "../../x")),
            file(&many),
            format!(
                r#"{{"version":1,"managers":[{{"link":"{link}","servers":[]}},{{"link":"{link}","servers":[]}}]}}"#
            ),
            r#"{"version":1,"managers":[{"link":"no link","servers":[]}]}"#.to_string(),
        ] {
            let (_temp, paths) = folder();
            fs::write(paths.state.join(FILE), &broken).unwrap();
            let servers = Servers::open(&paths).unwrap();
            assert!(servers.set_aside(), "{broken:.200}");
            assert!(servers.all().is_empty());
        }
        // While what is right is read.
        let (_temp, paths) = folder();
        let good = file(&server("a1-b2", "참나무 마을", "26.4.1"));
        fs::write(paths.state.join(FILE), good).unwrap();
        let servers = Servers::open(&paths).unwrap();
        assert!(!servers.set_aside());
        assert_eq!(named(&servers), ["참나무 마을"]);
    }

    /// A folder where the file is stands for one that cannot be read or written.
    #[test]
    fn a_list_that_cannot_be_opened_is_neither_put_aside_nor_written_over() {
        let (_temp, paths) = folder();
        fs::create_dir(paths.state.join(FILE)).unwrap();
        assert!(Servers::open(&paths).is_err());
        assert_eq!(beside(&paths), [FILE]);
    }

    #[test]
    fn a_list_that_cannot_be_written_stays_as_it_was() {
        let (_temp, paths) = folder();
        let mut servers = Servers::open(&paths).unwrap();
        servers.add(invite(1, 10)).unwrap();
        let file = paths.state.join(FILE);
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        assert!(servers.add(invite(2, 20)).is_err());
        assert!(servers.add(invite(1, 11)).is_err());
        assert!(servers.remove([1; 32]).is_err());
        assert!(servers.keep([1; 32], &[card("a", "a")]).is_err());
        assert_eq!(hosts(&servers), [1]);
        assert_eq!(servers.all()[0].invite, invite(1, 10));
        assert!(servers.all()[0].servers.is_empty());
    }

    #[test]
    fn no_more_managers_are_kept_than_the_limit() {
        let (_temp, paths) = folder();
        let mut servers = Servers::open(&paths).unwrap();
        for host in 0..MAX_MANAGERS as u8 {
            servers.add(invite(host, 1)).unwrap();
        }
        let more = servers.add(invite(200, 1));
        assert!(matches!(more, Err(crate::Error::TooMany)), "{more:?}");
        // A new link of one that is kept is taken still.
        servers.add(invite(0, 2)).unwrap();
        assert_eq!(servers.all().len(), MAX_MANAGERS);
        assert_eq!(servers.all()[0].invite, invite(0, 2));
    }

    /// The secrets are in it.
    #[test]
    fn the_list_is_closed_to_other_accounts() {
        let (_temp, paths) = folder();
        Servers::open(&paths).unwrap().add(invite(1, 10)).unwrap();
        let (owner, access, user) = crate::one::tests::owner_and_access(&paths.state.join(FILE));
        assert_eq!(owner, user);
        assert_eq!(access.matches("(A;").count(), 3, "{access}");
        for who in [&user, "SY", "BA"] {
            assert!(access.contains(&format!(";;;{who})")), "{who}: {access}");
        }
    }

    #[test]
    fn a_secret_is_in_no_debug_text() {
        let (_temp, paths) = folder();
        let mut servers = Servers::open(&paths).unwrap();
        servers.add(invite(1, 213)).unwrap();
        let text = format!("{servers:?}");
        assert!(text.contains("Secret(..)"), "{text}");
        assert!(!text.contains("213, 213"), "{text}");
        assert!(!text.contains(&invite(1, 213).link()), "{text}");
    }

    #[test]
    fn a_list_that_others_were_let_into_is_closed_before_it_is_read() {
        let (_temp, paths) = folder();
        let mut servers = Servers::open(&paths).unwrap();
        servers.add(invite(1, 2)).unwrap();
        let file = paths.state.join("servers.json");
        let done = std::process::Command::new("icacls")
            .arg(&file)
            .args(["/grant", "*S-1-1-0:F", "/Q"])
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
        let servers = Servers::open(&paths).unwrap();
        assert_eq!(hosts(&servers), [1]);
        let (_, access, _) = crate::one::tests::owner_and_access(&file);
        assert!(!access.contains(";;;WD)"), "{access}");
    }

    #[test]
    fn once_closed_nothing_more_is_written() {
        let (_temp, paths) = folder();
        let mut servers = Servers::open(&paths).unwrap();
        servers.add(invite(1, 2)).unwrap();
        servers.close();
        assert!(matches!(servers.add(invite(3, 4)), Err(Error::Closed)));
        assert!(matches!(servers.remove([1; 32]), Err(Error::Closed)));
        assert_eq!(hosts(&Servers::open(&paths).unwrap()), [1]);
    }

    #[test]
    fn a_list_with_a_second_name_is_not_taken() {
        let (temp, paths) = folder();
        let mut servers = Servers::open(&paths).unwrap();
        servers.add(invite(1, 2)).unwrap();
        let file = paths.state.join("servers.json");
        fs::hard_link(&file, temp.path().join("elsewhere")).unwrap();
        let kept = fs::read(&file).unwrap();
        let opened = Servers::open(&paths);
        assert!(matches!(
            opened,
            Err(Error::Core(mcsm_core::Error::UnsafeFolder(_)))
        ));
        assert_eq!(fs::read(&file).unwrap(), kept);
    }
}
