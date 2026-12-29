//! What the page of the launcher reads and changes: the host's side of what
//! friends get. All of it reads and writes the disk.

use std::{collections::HashSet, path::PathBuf};

use mcsm_core::{
    CoreCtx, Error, Result, config,
    content::{Kind, modrinth::Version},
    friends::{Added, Defaults, Friends, InTheWay, Own, Unsent, in_the_way},
    run::Supervisor,
};
use mcsm_link::{Loader, Pack, Place};

const PROXIES: &str = "prevent-proxy-connections";

/// What the host chose of one server, and what of its settings is in the way of
/// friends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choices {
    /// Whether friends see the server.
    pub shown: bool,
    /// What is for friends only.
    pub own: Vec<Added>,
    pub defaults: Defaults,
    /// The mod loader a friend's game takes, if it takes one.
    pub loader: Option<Loader>,
    pub way: InTheWay,
}

/// What friends get of one server now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    pub pack: Pack,
    /// The names of the server's mods that are not as they are now at its next
    /// start, in lower case.
    pub next_start: HashSet<String>,
    /// What was chosen for friends and is not on the list.
    pub unsent: Vec<Unsent>,
}

/// A file that was put in for friends, with what it took the place of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Put {
    pub added: Added,
    pub replaced: Vec<Added>,
}

pub(crate) fn choices(ctx: &CoreCtx, id: &str) -> Result<Choices> {
    let (dir, game) = ctx.store.with_server(id, |server| {
        Ok((server.dir.clone(), server.config.game.clone()))
    })?;
    let friends = Friends::open(&ctx.paths);
    // First: it settles what an older choice of the loader was for.
    let loader = ctx.contents.friends_loader(id)?;
    Ok(Choices {
        // The record is read for this: one that cannot be is an error, not a
        // server that is hidden.
        own: friends.own(id)?,
        shown: friends.shown(id),
        defaults: friends.defaults(id)?,
        loader,
        way: in_the_way(&dir, &game),
    })
}

pub(crate) async fn sent(ctx: CoreCtx, id: String) -> Result<Sent> {
    let (pack, unsent) = ctx.contents.for_friends_told(&id).await?;
    // A server without mods has no list of them.
    let mods = ctx.contents.list(&id, Kind::Mod).await.unwrap_or_default();
    let next_start = mods
        .into_iter()
        .filter(|item| item.waiting.is_some())
        .map(|item| item.file.to_lowercase())
        .collect();
    Ok(Sent {
        pack,
        next_start,
        unsent,
    })
}

/// How many of the servers friends see.
pub(crate) fn shown_count(ctx: &CoreCtx) -> usize {
    let friends = Friends::open(&ctx.paths);
    let ids = ctx.store.ids();
    ids.iter().filter(|id| friends.shown(id)).count()
}

pub(crate) fn put_file(ctx: &CoreCtx, id: &str, place: Place, file: PathBuf) -> Result<Put> {
    let friends = Friends::open(&ctx.paths);
    let (added, replaced) = friends.put_over(id, place, Own::File(file))?;
    Ok(Put { added, replaced })
}

/// Puts in the project of Modrinth's, with what it needs. Nothing where no
/// version of it fits.
pub(crate) async fn put_found(
    ctx: CoreCtx,
    id: String,
    place: Place,
    project: String,
    title: String,
) -> Result<Vec<Put>> {
    let chosen = ctx
        .contents
        .choose_for_friends(&id, place, &project, &title);
    let chosen = chosen.await?;
    let paths = ctx.paths.clone();
    let done =
        tokio::task::spawn_blocking(move || put_all(&Friends::open(&paths), &id, place, chosen));
    done.await.unwrap_or_else(|_| {
        Err(Error::Io {
            path: PathBuf::new(),
            source: std::io::Error::other("the task broke off"),
        })
    })
}

/// Puts in each of `chosen`, or none.
fn put_all(
    friends: &Friends,
    id: &str,
    place: Place,
    chosen: Vec<(String, Version)>,
) -> Result<Vec<Put>> {
    let mut puts = Vec::new();
    for (title, version) in chosen {
        match friends.put_over(id, place, Own::Modrinth { title, version }) {
            Ok((added, replaced)) => puts.push(Put { added, replaced }),
            Err(error) => {
                // All of it or nothing. Where that cannot be taken back, why is
                // what is said.
                if let Err(stays) = unput(friends, id, puts) {
                    tracing::warn!(kind = error.kind(), "cannot put a found project in");
                    return Err(stays);
                }
                return Err(error);
            }
        }
    }
    Ok(puts)
}

fn unput(friends: &Friends, id: &str, puts: Vec<Put>) -> Result<()> {
    let puts: Vec<(&Added, &[Added])> = puts
        .iter()
        .map(|put| (&put.added, &put.replaced[..]))
        .collect();
    friends.unput_all(id, &puts)
}

/// Takes back what was put in.
pub(crate) fn take_back(ctx: &CoreCtx, id: &str, puts: Vec<Put>) -> Result<()> {
    unput(&Friends::open(&ctx.paths), id, puts)
}

/// Lets those in who do not come from where their account signed in: who comes
/// through the manager does not.
pub(crate) fn allow_proxies(ctx: &CoreCtx, supervisor: &Supervisor, id: &str) -> Result<()> {
    let files = ctx.store.with_server(id, |server| {
        Ok(config::discover(&server.dir, server.config.kind))
    })?;
    let settings = files
        .into_iter()
        .find(|file| file.path == "server.properties");
    let Some(settings) = settings else {
        return Err(Error::UnknownServer(id.to_string()));
    };
    let off = (vec![PROXIES.to_string()], config::Value::Bool(false));
    supervisor.save_config(id, &settings, &[off])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use mcsm_core::{
        content::{
            Sha512,
            modrinth::{Channel, VersionFile},
        },
        paths::Paths,
    };

    use super::*;

    const ID: &str = "lab";

    struct Kept {
        temp: tempfile::TempDir,
        paths: Paths,
        friends: Friends,
    }

    impl Kept {
        fn new() -> Kept {
            let temp = tempfile::tempdir().unwrap();
            let paths = Paths::with_roots(&temp.path().join("home"), &temp.path().join("local"));
            let friends = Friends::open(&paths);
            Kept {
                temp,
                paths,
                friends,
            }
        }

        /// Puts in a jar that holds nothing but `words`.
        fn put(&self, name: &str, words: &[u8]) -> Put {
            // A zip with nothing in it but its comment, which a jar is.
            let mut jar = vec![0x50, 0x4b, 0x05, 0x06];
            jar.resize(20, 0);
            jar.extend((words.len() as u16).to_le_bytes());
            jar.extend(words);
            let file = self.temp.path().join(name);
            std::fs::write(&file, jar).unwrap();
            let (added, replaced) = self
                .friends
                .put_over(ID, Place::Mod, Own::File(file))
                .unwrap();
            Put { added, replaced }
        }

        fn lose_copy(&self, of: &Added) {
            let copies = self.paths.state.join("friends").join(ID);
            std::fs::remove_file(copies.join(of.sha512.hex())).unwrap();
        }

        fn hashes(&self) -> Vec<Sha512> {
            let own = self.friends.own(ID).unwrap();
            own.iter().map(|one| one.sha512).collect()
        }
    }

    fn gone(result: Error) {
        let Error::Io { source, .. } = &result else {
            panic!("{result:?}");
        };
        assert_eq!(source.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn nothing_of_a_putting_in_is_taken_back_where_a_copy_is_gone() {
        let kept = Kept::new();
        let old = [kept.put("a.jar", b"a").added, kept.put("b.jar", b"b").added];
        let puts = vec![kept.put("a.jar", b"a2"), kept.put("b.jar", b"b2")];
        let now = kept.hashes();
        // That of the first, which is taken back last.
        kept.lose_copy(&old[0]);

        gone(unput(&kept.friends, ID, puts).unwrap_err());

        assert_eq!(kept.hashes(), now);
    }

    #[test]
    fn a_putting_in_that_breaks_off_says_what_cannot_be_taken_back() {
        let kept = Kept::new();
        let old = kept.put("sodium.jar", b"mine").added;
        kept.lose_copy(&old);
        let version = |project: &str, url: String| Version {
            id: "v1".to_string(),
            project: project.to_string(),
            number: "1".to_string(),
            channel: Channel::Release,
            published: std::time::SystemTime::UNIX_EPOCH,
            games: Vec::new(),
            loaders: Vec::new(),
            environment: None,
            needs: Vec::new(),
            files: vec![VersionFile {
                name: format!("{project}.jar"),
                url,
                sha512: Sha512([7; 64]),
                size: 1,
            }],
        };
        let at = "https://cdn.modrinth.com/data/sodium/versions/v1/sodium.jar";
        // The second is refused: its address is none of Modrinth's.
        let chosen = vec![
            ("Sodium".to_string(), version("sodium", at.to_string())),
            (
                "Other".to_string(),
                version("other", "https://example.com/o.jar".to_string()),
            ),
        ];

        gone(put_all(&kept.friends, ID, Place::Mod, chosen).unwrap_err());

        assert_eq!(kept.friends.own(ID).unwrap()[0].title, "Sodium");
    }
}
