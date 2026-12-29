//! What the page of the launcher reads and changes: the host's side of what
//! friends get. All of it reads and writes the disk.

use std::{collections::HashSet, path::PathBuf};

use mcsm_core::{
    CoreCtx, Error, Result, config,
    content::Kind,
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
    Ok(Choices {
        // The record is read for this: one that cannot be is an error, not a
        // server that is hidden.
        own: friends.own(id)?,
        shown: friends.shown(id),
        defaults: friends.defaults(id)?,
        loader: ctx.contents.friends_loader(id)?,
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
    let done = tokio::task::spawn_blocking(move || {
        let friends = Friends::open(&paths);
        let mut puts = Vec::new();
        for (title, version) in chosen {
            match friends.put_over(&id, place, Own::Modrinth { title, version }) {
                Ok((added, replaced)) => puts.push(Put { added, replaced }),
                Err(error) => {
                    // All of it or nothing.
                    let _ = unput(&friends, &id, puts);
                    return Err(error);
                }
            }
        }
        Ok(puts)
    });
    done.await.unwrap_or_else(|_| {
        Err(Error::Io {
            path: PathBuf::new(),
            source: std::io::Error::other("the task broke off"),
        })
    })
}

fn unput(friends: &Friends, id: &str, puts: Vec<Put>) -> Result<()> {
    for put in puts.into_iter().rev() {
        friends.unput(id, &put.added, &put.replaced)?;
    }
    Ok(())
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
