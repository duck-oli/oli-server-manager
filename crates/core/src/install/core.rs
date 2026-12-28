//! The core of a server apart from the server: having one in a folder, and the
//! note of what the app put into a server as its core.

use std::io;
use std::path::{Path, PathBuf};

use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

use super::{InstallRequest, Making, Progress, Stage, Tools, file_error};
use crate::cores::{self, CoreList};
use crate::model::{ArclightLoader, JavaChoice, LaunchSpec, ServerKind};
use crate::paths::is_file_name;
use crate::provider::Provider;
use crate::store::write_json;
use crate::{Error, Result};

/// Which core is to be had.
pub(crate) struct CoreWant {
    pub kind: ServerKind,
    pub loader: Option<ArclightLoader>,
    pub game: String,
    /// `None` takes the provider's default.
    pub build: Option<String>,
    pub java: JavaChoice,
}

impl CoreWant {
    /// The core of the server that is asked for.
    pub(crate) fn of(req: &InstallRequest) -> CoreWant {
        CoreWant {
            kind: req.kind,
            loader: req.loader,
            game: req.game.clone(),
            build: req.build.clone(),
            java: req.java.clone(),
        }
    }
}

/// A core that is in its folder.
#[derive(Debug)]
pub(crate) struct Ready {
    pub launch: LaunchSpec,
    pub java_major: u32,
    /// The Java that runs the server.
    pub java: PathBuf,
    pub build: String,
    /// What the app put into the folder.
    pub list: CoreList,
}

/// Puts the core into `dir`: the one that is kept is copied, else it is
/// downloaded, made and kept. Neither a `server.json` nor the EULA is written.
/// `tx` has to be read while this runs.
pub(crate) async fn core_into(
    tools: &Tools,
    p: &dyn Provider,
    want: &CoreWant,
    dir: &Stage,
    tx: &UnboundedSender<Progress>,
    cancel: &CancellationToken,
) -> Result<Ready> {
    let making = Making {
        tools,
        want,
        tx,
        cancel,
    };
    let gathered = making.gather(p, dir, None).await?;
    match gathered.unlisted {
        // Without the list nothing could be moved out of `dir`.
        Some(error) => Err(error),
        None => Ok(gathered.ready),
    }
}

/// Which Java the core that is wanted runs with, as its publisher says now.
/// Nothing is downloaded for it.
pub(crate) async fn java_major_of(tools: &Tools, p: &dyn Provider, want: &CoreWant) -> Result<u32> {
    let (tx, _unheard) = tokio::sync::mpsc::unbounded_channel();
    let making = Making {
        tools,
        want,
        tx: &tx,
        cancel: &CancellationToken::new(),
    };
    Ok(making.order(p).await?.1.java_major)
}

/// Where the list of the core the app put into a server is noted.
fn note_file(state: &Path, id: &str) -> Result<PathBuf> {
    // An id is read from a `server.json`, which anyone can write.
    if !is_file_name(id) {
        return Err(Error::BadName(id.to_string()));
    }
    Ok(state.join("cores").join(format!("{id}.json")))
}

/// Notes what the app put into a server as its core: `state/cores/<id>.json`.
pub(crate) fn note_core(state: &Path, id: &str, list: &CoreList) -> Result<()> {
    let file = note_file(state, id)?;
    let folder = state.join("cores");
    std::fs::create_dir_all(&folder).map_err(|source| file_error(&folder, source))?;
    write_json(&file, list)
}

/// What the app put into a server as its core, if that is noted and can be read.
pub(crate) fn noted_core(state: &Path, id: &str) -> Option<CoreList> {
    let body = std::fs::read(note_file(state, id).ok()?).ok()?;
    serde_json::from_slice(&body).ok().filter(cores::sound)
}

/// Removes that note, for a server that is in the list no more.
pub(crate) fn forget_core(state: &Path, id: &str) -> Result<()> {
    let Ok(file) = note_file(state, id) else {
        return Ok(());
    };
    match std::fs::remove_file(&file) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            tracing::warn!(server = id, kind = ?error.kind(), "the note of a core stays");
            Err(file_error(&file, error))
        }
        _ => Ok(()),
    }
}
