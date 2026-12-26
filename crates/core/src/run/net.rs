//! Has a server that is about to start tell what it sends and receives.
//!
//! The server comes first: whatever could keep it from starting, or show in its
//! console, means that it starts without.

use std::io;
use std::path::Path;
use std::time::Duration;

use super::args::{arg_files, exclude_agents, launch_args, split_args};
use super::process::{Process, time};
use crate::java::starts_with;
use crate::model::{JavaChoice, Server, ServerConfig};
use crate::net_agent::{NetAgent, NoNet, agent_folder, hold_shared, shared_folder};
use crate::paths::Paths;

/// How much later than a folder of its own a process may seem to have started.
const CLOCK_ERROR: Duration = Duration::from_secs(2);

/// What hears of the network of a server that the Java at `exe` is to run, and the
/// option that Java needs for it. `Err` if it cannot be measured.
pub(super) async fn equip(
    paths: &Paths,
    program_data: Option<&Path>,
    server: &Server,
    exe: &Path,
) -> Result<(NetAgent, String), NoNet> {
    let (paths, server) = (paths.clone(), server.clone());
    let program_data = program_data.map(Path::to_path_buf);
    let is_custom = matches!(server.config.java, JavaChoice::Custom { .. });
    let prepared = tokio::task::spawn_blocking(move || {
        let shared = program_data.as_deref();
        clean(&agent_folder(&paths));
        // Only if it is there and private, as someone else may have made it.
        if let Some(shared) = shared
            && shared_folder(shared).exists()
            && let Ok(_held) = hold_shared(shared)
        {
            clean(&shared_folder(shared));
        }
        if excludes_agents(&server.dir, &server.config) {
            return Err(NoNet::Options);
        }
        let agent = NetAgent::listen().map_err(|error| {
            tracing::warn!(%error, "cannot listen for what a server sends");
            NoNet::Failed
        })?;
        let option = agent.jvm_arg(&paths, &server.dir, shared);
        Ok((agent, option.ok_or(NoNet::Failed)?))
    });
    let (agent, option) = prepared.await.unwrap_or(Err(NoNet::Failed))?;
    // The user's own can be any Java, or one that lacks something. Without what
    // follows the path the agent does nothing.
    let (load, _) = option.split_once('=').ok_or(NoNet::Failed)?;
    if is_custom && !starts_with(exe, load).await {
        tracing::info!("the chosen Java does not start with an agent");
        return Err(NoNet::Java);
    }
    Ok((agent, option))
}

/// Whether the options of a server, those in files included, do not go with an agent.
fn excludes_agents(dir: &Path, config: &ServerConfig) -> bool {
    if exclude_agents(&config.jvm_args) {
        return true;
    }
    let mut options = split_args(&config.jvm_args).unwrap_or_default();
    options.extend(launch_args(&config.launch).unwrap_or_default());
    arg_files(&options).any(|file| {
        let text = std::fs::read(dir.join(file)).unwrap_or_default();
        exclude_agents(&String::from_utf8_lossy(&text))
    })
}

/// Removes what the Java of servers that have ended has left in `folder`.
fn clean(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        // The entry's own type: a link is no folder.
        if let Some(pid) = name.to_str().and_then(owner)
            && entry.file_type().is_ok_and(|kind| kind.is_dir())
            && is_left(pid, &entry)
            && let Err(error) = std::fs::remove_dir_all(entry.path())
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(kind = %error.kind(), "cannot remove what a server left");
        }
    }
}

/// The process a folder is of. Java names it `2026_12_27_13_05_59_<pid>`, sometimes
/// with one more number.
fn owner(name: &str) -> Option<u32> {
    let parts: Vec<&str> = name.split('_').collect();
    let is_number = |part: &&str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let ours = matches!(parts.len(), 7 | 8) && parts.iter().all(is_number);
    ours.then(|| parts[6].parse().ok())?
}

/// Whether the process a folder is of has ended. Another one may have its number now.
fn is_left(pid: u32, folder: &std::fs::DirEntry) -> bool {
    match Process::open(pid, false) {
        Ok(None) => true,
        Ok(Some(process)) if process.has_ended() => true,
        Ok(Some(process)) => {
            let made = folder.metadata().and_then(|meta| meta.created());
            match (process.started(), made) {
                (Ok(started), Ok(made)) => time(started) > made + CLOCK_ERROR,
                _ => false,
            }
        }
        // It cannot be told.
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_owner_is_in_the_name() {
        assert_eq!(owner("2026_12_27_01_02_03_4001"), Some(4001));
        assert_eq!(owner("2026_12_27_01_02_03_4001_12"), Some(4001));
        for other in [
            "",
            "4001",
            "2026_12_27_01_02_03_",
            "2026_12_27_01_02_03",
            "2026_12_27_01_02_03_4001_1_2",
            "2026_12_27_01_02_03_99999999999",
            "2026_12_27_01_02_x_4001",
        ] {
            assert_eq!(owner(other), None, "{other}");
        }
    }
}
