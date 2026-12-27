//! Has a server that is about to start tell what it sends and receives.
//!
//! The server comes first: whatever could keep it from starting, or show in its
//! console, means that it starts without.

use std::io::ErrorKind;
use std::path::Path;

use super::args::{arg_files, exclude_agents, launch_args, split_args};
use crate::java::{arg_file_words, starts_with};
use crate::model::{JavaChoice, Server, ServerConfig};
use crate::net_agent::{NetAgent, NoNet, agent_folder, clean, hold_shared, shared_folder};
use crate::paths::Paths;
use crate::store::read_up_to;

/// The largest argument file that is looked into. Forge's have a few thousand bytes.
const MAX_ARG_FILE: u64 = 1 << 20;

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
            tracing::warn!(kind = %error.kind(), "cannot listen for what a server sends");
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
    let mut options = split_args(&config.jvm_args).unwrap_or_default();
    if exclude_agents(&options) {
        return true;
    }
    let (before, program) = launch_args(&config.launch).unwrap_or_default();
    options.extend(before.into_iter().chain(program));
    arg_files(&options).any(|file| {
        let text = match read_up_to(&dir.join(file), MAX_ARG_FILE) {
            Ok(text) => text,
            // It could say anything.
            Err(error) if error.kind() == ErrorKind::FileTooLarge => return true,
            Err(_) => Vec::new(),
        };
        // Java does not look into the files that are named in one.
        exclude_agents(&arg_file_words(&String::from_utf8_lossy(&text)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{JavaVendor, LaunchSpec, ServerKind};

    fn excluded(dir: &Path, jvm_args: &str) -> bool {
        let config = ServerConfig {
            schema: 1,
            id: "a".to_string(),
            name: "a".to_string(),
            kind: ServerKind::Forge,
            loader: None,
            game: "1.21.1".to_string(),
            build: "7".to_string(),
            java: JavaChoice::Vendor(JavaVendor::Adoptium),
            java_major: 21,
            memory_mb: 512,
            jvm_args: jvm_args.to_string(),
            launch: LaunchSpec::ArgFiles {
                files: vec!["user_jvm_args.txt".to_string()],
            },
            color: 0,
            settings_ready: false,
        };
        excludes_agents(dir, &config)
    }

    #[test]
    fn options_are_known_by_their_names() {
        let dir = tempfile::tempdir().unwrap();
        let excluding = [
            "-XX:AOTCache=a.aot",
            "-XX:AOTMode=auto",
            "-Xshare:auto",
            "-Xshare:off",
            "-XX:SharedArchiveFile=a.jsa",
            "-XX:ArchiveClassesAtExit=a.jsa",
            "-XX:+AutoCreateSharedArchive",
            "-XX:+RecordDynamicDumpInfo",
            "-XX:+RequireSharedSpaces",
            "--limit-modules java.base",
            "--limit-modules=java.base",
        ];
        let harmless = [
            "",
            "-Dnote=SharedArchive",
            "-Dnote=-Xshare:auto",
            "-Dcache=C:/-XX:AOTCache/a",
            "\"-Dnote=see -Xshare:auto and --limit-modules\"",
            "-XX:HeapDumpPath=C:/SharedArchiveFile=/dump",
            "-XX:-AutoCreateSharedArchive",
            "--limit-modules-not=java.base",
            "-Xshared",
        ];
        let file = dir.path().join("user_jvm_args.txt");
        for (options, expected) in [(&excluding[..], true), (&harmless[..], false)] {
            for option in options {
                std::fs::write(&file, "-Da=1").unwrap();
                assert_eq!(excluded(dir.path(), option), expected, "{option}");
                std::fs::write(&file, format!("-Da=1\n{option}\n-Db=2")).unwrap();
                assert_eq!(excluded(dir.path(), ""), expected, "{option} in a file");
            }
        }
    }

    #[test]
    fn an_argument_file_too_large_to_be_read_goes_without_an_agent() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("user_jvm_args.txt");
        let text = |length: usize| format!("#{}", "x".repeat(length - 1));
        std::fs::write(&file, text(MAX_ARG_FILE as usize)).unwrap();
        assert!(!excluded(dir.path(), ""));
        std::fs::write(&file, text(MAX_ARG_FILE as usize + 1)).unwrap();
        assert!(excluded(dir.path(), ""));
    }

    #[test]
    fn argument_files_are_read_as_java_reads_them() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        write("user_jvm_args.txt", "-Da=1");
        write(
            "mine.txt",
            "# -Xshare:auto\n-Da=1 # --limit-modules java.base",
        );
        assert!(!excluded(dir.path(), "@mine.txt"));
        // Java does not look into a file that a file names.
        write("inner.txt", "-Xshare:auto");
        write("mine.txt", "-Da=1\n@inner.txt");
        assert!(!excluded(dir.path(), "@mine.txt"));
        assert!(excluded(dir.path(), "@inner.txt"));
        // Quotes are not part of a word.
        write("mine.txt", "-Da=1 \"-Xsh\"are:auto");
        assert!(excluded(dir.path(), "@mine.txt"));
        assert!(excluded(dir.path(), "\"-Xshare\":auto"));
        assert!(!excluded(dir.path(), "@missing.txt"));
    }
}
