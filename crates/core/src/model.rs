//! What is known about a server.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServerKind {
    Vanilla,
    Fabric,
    Forge,
    NeoForge,
    Quilt,
    Paper,
    Spigot,
    Purpur,
    Arclight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ArclightLoader {
    Forge,
    NeoForge,
    Fabric,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JavaVendor {
    #[default]
    Mojang,
    Adoptium,
}

/// What Java may take beside the memory a server is given, in MB. Servers that ran
/// well were measured at 1024 MB of heap with up to 1452, and 2048 with up to 2456.
pub const JAVA_OWN_MB: u32 = 512;

/// Which Java runs a server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JavaChoice {
    /// Adoptium for Java 8, otherwise the vendor from the app settings.
    Auto,
    Vendor(JavaVendor),
    Custom {
        path: PathBuf,
    },
}

/// What Java is told to start. Paths are relative to the server folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LaunchSpec {
    Jar { file: String },
    ArgFiles { files: Vec<String> },
}

/// The contents of a server folder's `server.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerConfig {
    pub schema: u32,
    pub id: String,
    pub name: String,
    pub kind: ServerKind,
    pub loader: Option<ArclightLoader>,
    pub game: String,
    /// The publisher's name of the build. Empty when it is not known, as that of
    /// a folder that was added may not be.
    pub build: String,
    pub java: JavaChoice,
    pub java_major: u32,
    pub memory_mb: u32,
    pub jvm_args: String,
    pub launch: LaunchSpec,
    pub color: u8,
    /// Set by a list of settings that was made at the install, by the server or
    /// by the Vanilla server of its version, or when the server first got ready:
    /// by its ready line or by answering at its port. It says nothing of how long
    /// `server.properties` is.
    #[serde(default)]
    pub settings_ready: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    pub dir: PathBuf,
    pub config: ServerConfig,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_round_trips() {
        let config = ServerConfig {
            schema: 1,
            id: "a1".into(),
            name: "참나무 마을".into(),
            kind: ServerKind::NeoForge,
            loader: None,
            game: "26.4.1".into(),
            build: "26.4.1.10".into(),
            java: JavaChoice::Vendor(JavaVendor::Adoptium),
            java_major: 25,
            memory_mb: 4096,
            jvm_args: "-XX:+UseG1GC".into(),
            launch: LaunchSpec::ArgFiles {
                files: vec!["libraries/net/neoforged/win_args.txt".into()],
            },
            color: 3,
            settings_ready: true,
        };
        let json = serde_json::to_string(&config).unwrap();
        assert!(json.contains("\"kind\":\"neoforge\""), "{json}");
        assert_eq!(serde_json::from_str::<ServerConfig>(&json).unwrap(), config);
    }
}
