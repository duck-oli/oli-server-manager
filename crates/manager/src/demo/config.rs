//! The settings files of the demo's servers, which lie in the same folders the
//! files page shows, and what the settings and app settings pages ask for.

use std::path::PathBuf;

use mcsm_core::{
    Error, Result,
    config::{Change, ConfigFile, Document, Format, Properties, Value, basic_entries},
    java::JavaHome,
    model::{JavaVendor, ServerConfig, ServerKind},
};

use super::DemoBackend;
use crate::backend::ParentFolder;

/// What the settings files of a demo server were asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigCall {
    Files,
    Read(String),
    Save(String, Vec<Change>),
    /// The file and the text it was given.
    SaveRaw(String, String),
}

fn yaml(path: &str) -> ConfigFile {
    let label = path.rsplit('/').next().unwrap_or(path).to_string();
    ConfigFile {
        path: path.to_string(),
        label,
        format: Format::Yaml,
    }
}

fn parse(file: &ConfigFile, text: &str) -> Result<Document> {
    Document::parse(file.format, text).map_err(|source| Error::Parse {
        file: file.path.clone(),
        source,
    })
}

fn stored(value: &Value) -> String {
    match value {
        Value::Bool(value) => value.to_string(),
        Value::Int(value) => value.to_string(),
        Value::Float(text) | Value::Text(text) => text.clone(),
        Value::List(items) => items.join(","),
        Value::Complex => String::new(),
    }
}

impl DemoBackend {
    /// The settings files of a server, of the folder the files page shows.
    pub(super) fn settings_files(&self, id: &str) -> Vec<ConfigFile> {
        self.config_call(id, ConfigCall::Files);
        let kind = self.config_of_server(id).map(|config| config.kind);
        let paths = self.file_paths(id);
        let has = |path: &str| paths.iter().any(|there| there == path);
        let mut found = Vec::new();
        let linked = self.lock().linked_properties.contains(id);
        if has("server.properties") && !linked {
            found.push(ConfigFile {
                path: "server.properties".to_string(),
                label: "server.properties".to_string(),
                format: Format::Properties,
            });
        }
        use ServerKind::{Arclight, Forge, NeoForge, Paper, Purpur, Spigot};
        let mut wanted = Vec::new();
        if matches!(kind, Some(Spigot | Paper | Purpur | Arclight)) {
            wanted.extend(["bukkit.yml", "spigot.yml", "commands.yml"]);
        }
        if matches!(kind, Some(Paper | Purpur)) {
            wanted.extend([
                "config/paper-global.yml",
                "config/paper-world-defaults.yml",
                "paper.yml",
            ]);
        }
        if kind == Some(Purpur) {
            wanted.push("purpur.yml");
        }
        found.extend(wanted.into_iter().filter(|path| has(path)).map(yaml));
        if kind == Some(Arclight) && has("arclight.conf") {
            found.push(ConfigFile {
                path: "arclight.conf".to_string(),
                label: "arclight.conf".to_string(),
                format: Format::Raw,
            });
        }
        if matches!(kind, Some(Forge | NeoForge)) {
            let toml = |path: &String| {
                let name = path.rsplit('/').next().unwrap_or(path).to_string();
                ConfigFile {
                    path: path.clone(),
                    label: name,
                    format: Format::Toml,
                }
            };
            found.extend(
                paths
                    .iter()
                    .filter(|path| {
                        path.starts_with("config/")
                            && path.ends_with(".toml")
                            && (path.as_str() == "config/fml.toml" || path.contains("forge"))
                    })
                    .map(toml),
            );
            found.extend(
                paths
                    .iter()
                    .filter(|path| {
                        path.starts_with("world/serverconfig/") && path.ends_with(".toml")
                    })
                    .map(toml),
            );
        }
        found
    }

    fn config_text(&self, id: &str, file: &ConfigFile) -> Option<String> {
        let text = self.file_text(id, &file.path);
        match text {
            // As the core has it, by the version of the server.
            None if file.path == "server.properties" => {
                let inner = self.lock();
                let server = inner.servers.iter().find(|server| server.config.id == id);
                let game = server.map(|server| server.config.game.as_str());
                Some(String::from_utf8_lossy(&basic_entries(game)).into_owned())
            }
            text => text,
        }
    }

    fn missing(file: &ConfigFile) -> Error {
        Error::Io {
            path: PathBuf::from(&file.path),
            source: std::io::ErrorKind::NotFound.into(),
        }
    }

    pub(super) fn read_settings(&self, id: &str, file: &ConfigFile) -> Result<Document> {
        self.config_call(id, ConfigCall::Read(file.path.clone()));
        if file.path == "server.properties" && self.lock().linked_properties.contains(id) {
            return Err(Error::Link {
                name: file.path.clone(),
            });
        }
        let text = self
            .config_text(id, file)
            .ok_or_else(|| Self::missing(file))?;
        parse(file, &text)
    }

    pub(super) fn save_settings_file(
        &self,
        id: &str,
        file: &ConfigFile,
        changes: Vec<Change>,
    ) -> Result<Document> {
        self.config_call(id, ConfigCall::Save(file.path.clone(), changes.clone()));
        self.failed_save(id, &file.path)?;
        let text = self
            .config_text(id, file)
            .ok_or_else(|| Self::missing(file))?;
        let saved = if file.format == Format::Properties {
            let mut properties = Properties::parse(text.as_bytes());
            for (key, value) in &changes {
                properties.set(&key.join("."), &stored(value));
            }
            String::from_utf8_lossy(&properties.to_bytes()).into_owned()
        } else {
            let mut document = parse(file, &text)?;
            for (key, value) in &changes {
                document.set(key, value.clone())?;
            }
            document.text().to_string()
        };
        self.put_file(id, &file.path, &saved);
        parse(file, &saved)
    }

    pub(super) fn save_settings_text(
        &self,
        id: &str,
        file: &ConfigFile,
        original: &str,
        edited: &str,
    ) -> Result<Document> {
        self.config_call(
            id,
            ConfigCall::SaveRaw(file.path.clone(), edited.to_string()),
        );
        self.failed_save(id, &file.path)?;
        let document = parse(file, edited)?;
        if self.config_text(id, file).as_deref() != Some(original) {
            return Err(Error::ChangedOnDisk(PathBuf::from(&file.path)));
        }
        self.put_file(id, &file.path, edited);
        Ok(document)
    }

    fn config_call(&self, id: &str, call: ConfigCall) {
        self.lock()
            .settings_calls
            .entry(id.to_string())
            .or_default()
            .push(call);
    }

    fn failed_save(&self, id: &str, path: &str) -> Result<()> {
        let key = (id.to_string(), path.to_string());
        match self.lock().failing_saves.remove(&key) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    pub fn config_calls(&self, id: &str) -> Vec<ConfigCall> {
        self.lock()
            .settings_calls
            .get(id)
            .cloned()
            .unwrap_or_default()
    }

    /// The next save of this file answers this.
    pub fn fail_next_save(&self, id: &str, path: &str, error: Error) {
        self.lock()
            .failing_saves
            .insert((id.to_string(), path.to_string()), error);
    }

    pub fn fail_next_trash(&self, error: Error) {
        self.lock().trash_error = Some(error);
    }

    pub fn fail_next_settings_save(&self, error: Error) {
        self.lock().settings_error = Some(error);
    }

    /// Changes what the `server.json` of a server says.
    pub fn change_config(&self, id: &str, change: impl FnOnce(&mut ServerConfig)) {
        self.with_server_mut(id, |server| change(&mut server.config));
    }

    pub fn config_of(&self, id: &str) -> ServerConfig {
        self.config_of_server(id).expect("a listed server")
    }

    fn config_of_server(&self, id: &str) -> Option<ServerConfig> {
        self.with_server_mut(id, |server| server.config.clone())
    }

    /// The version every Java that is asked has; `None` for a file that is none.
    pub fn set_probed_java(&self, major: Option<u32>) {
        self.lock().adding.java = Some(major);
    }

    pub(super) fn probe(&self) -> Result<u32> {
        let major = self.lock().adding.java.unwrap_or(Some(25));
        major.ok_or_else(|| Error::NotJava(PathBuf::from("java.exe")))
    }

    /// The Java that are installed.
    pub fn set_installed_java(&self, installed: &[(JavaVendor, u32)]) {
        self.lock().installed_java = installed.to_vec();
    }

    pub(super) fn installed(&self, vendor: JavaVendor, major: u32) -> Option<JavaHome> {
        let there = self.lock().installed_java.contains(&(vendor, major));
        there.then(|| JavaHome {
            exe: PathBuf::from("java.exe"),
            vendor,
            major,
        })
    }

    /// What is said of a folder that new servers would be made in.
    pub fn set_folder_check(&self, dir: &str, is: ParentFolder) {
        self.lock().adding.parents.insert(dir.into(), is);
    }

    /// [`DemoBackend::settings_mockup`] with its first server turned off.
    pub fn stopped_settings_mockup() -> DemoBackend {
        let demo = DemoBackend::settings_mockup();
        demo.turn_off_first();
        demo
    }

    /// The mockup with the settings files of its first server, a Paper one.
    pub fn settings_mockup() -> DemoBackend {
        let demo = DemoBackend::mockup();
        demo.remove_file("oak", "bukkit.yml");
        demo.put_file("oak", "server.properties", PROPERTIES);
        demo.put_file("oak", "config/paper-global.yml", PAPER_GLOBAL);
        demo.put_file("oak", "config/paper-world-defaults.yml", PAPER_WORLD);
        demo.put_file("oak", "commands.yml", COMMANDS);
        demo.put_file(
            "build",
            "server.properties",
            "motd=건축 서버\nmax-players=10\n",
        );
        demo.set_installed_java(&[(JavaVendor::Mojang, 25)]);
        demo
    }
}

const PROPERTIES: &str = "#Minecraft server properties
accepts-transfers=false
allow-flight=false
allowed-connection-ids=
broadcast-console-to-ops=true
broadcast-rcon-to-ops=true
bug-report-link=
chat-spam-threshold-seconds=10
command-spam-threshold-seconds=10
difficulty=normal
enable-code-of-conduct=false
enable-jmx-monitoring=false
enable-legacy-status=true
enable-query=false
enable-rcon=false
enable-status=true
enforce-secure-profile=true
enforce-whitelist=false
entity-broadcast-range-percentage=100
force-gamemode=false
function-permission-level=2
gamemode=survival
generate-structures=true
generator-settings={}
hardcore=false
hide-online-players=false
initial-disabled-packs=
initial-enabled-packs=vanilla
level-name=world
level-seed=
level-type=minecraft\\:normal
log-ips=true
max-chained-neighbor-updates=1000000
max-players=20
max-tick-time=60000
max-world-size=29999984
motd=참나무 마을에 어서 오세요
network-compression-threshold=256
online-mode=true
op-permission-level=4
pause-when-empty-seconds=-1
player-idle-timeout=0
prevent-proxy-connections=false
query.port=25565
rate-limit=0
rcon.password=tulip-password
rcon.port=25575
region-file-compression=deflate
require-resource-pack=false
resource-pack=
resource-pack-id=
resource-pack-prompt=
resource-pack-sha1=
server-ip=
server-port=25565
simulation-distance=10
spawn-protection=16
status-contact-details=
sync-chunk-writes=true
use-native-transport=true
view-distance=10
white-list=true
";

const PAPER_GLOBAL: &str = "\
# This is the global configuration file for Paper.
_version: 31

chunk-loading-basic:
  # The maximum rate at which chunks will generate for any individual player. Set to -1 to disable this limit.
  player-max-chunk-generate-rate: -1.0
  # The maximum rate in chunks per second that the server will send to any individual player.
  player-max-chunk-send-rate: 75.0

collisions:
  # Sets whether the server should allow players to collide with one another.
  enable-player-collisions: true

commands:
  # Send tab completions to clients
  tab-completion: true

misc:
  # Ticks between server-wide saves of global data and player data.
  auto-save-interval: 6000
  # Use default to keep what the server chooses.
  io-threads: default

proxies:
  velocity:
    enabled: false
    # The secret shared with the proxy.
    secret: ''

watchdog:
  early-warning-every: 5000
";

const PAPER_WORLD: &str = "\
# This is the world defaults configuration file for Paper.
_version: 31

entities:
  spawning:
    # Whether mobs spawn per player, not per world.
    per-player-mob-spawns: true
    # How many mob spawns are tried at once; default follows bukkit.yml.
    spawn-limits:
      monster: default
      creature: default

environment:
  # Whether explosions damage items.
  disable-explosion-knockback: false

chunks:
  # Ticks between chunk auto saves.
  auto-save-interval: default
  delay-chunk-unloads-by: 10s
  entity-per-chunk-save-limit:
    arrow: -1
";

const COMMANDS: &str = "\
# This is the configuration file for commands.
command-block-overrides: []
ignore-vanilla-permissions: false
aliases:
  icanhasbukkit:
    - version $1-
";
