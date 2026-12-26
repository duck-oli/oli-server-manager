//! Has a server that is about to start tell what it sends and receives.
//!
//! The server comes first: whatever could keep it from starting, or show in its
//! console, means that it starts without.

use std::path::Path;

use super::args::{arg_files, exclude_agents, launch_args, split_args};
use crate::java::starts_with;
use crate::model::{JavaChoice, Server, ServerConfig};
use crate::net_agent::{NetAgent, NoNet, agent_folder, clean, hold_shared, shared_folder};
use crate::paths::Paths;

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
