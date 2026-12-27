//! What closes the hole in the Log4j of old servers (CVE-2021-44228).

use std::path::Path;

use super::log4j_era;
use crate::Result;
use crate::files::handles::is_link;
use crate::model::{ServerConfig, ServerKind};
use crate::store::{read_up_to, write_atomic};

/// What an old server needs against the hole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Log4jFix {
    /// Settings for Log4j, in a file of this name in the server's folder. The name is
    /// the app's own, so that no file of the user is in the way.
    ConfigFile {
        name: &'static str,
        text: &'static str,
    },
    /// An option for Java alone.
    Flag,
}

/// Its Log4j looks a message up whatever the pattern says, so lines are left out.
const FROM_1_7: Log4jFix = Log4jFix::ConfigFile {
    name: "oli-log4j2-1.7.xml",
    text: include_str!("log4j/1.7.xml"),
};
const FROM_1_12: Log4jFix = Log4jFix::ConfigFile {
    name: "oli-log4j2-1.12.xml",
    text: include_str!("log4j/1.12.xml"),
};

/// What closes the hole for a version, in the ways Mojang names. Only for Mojang's
/// own server, which Forge runs as it is up to 1.11.2. The other kinds have closed it
/// in builds of December 2021 and later, not in older ones: see
/// `may_have_log4j_hole`.
pub fn log4j_fix(kind: ServerKind, game: &str) -> Option<Log4jFix> {
    let era = log4j_era(game)?;
    let is_mojangs = match kind {
        ServerKind::Vanilla => true,
        ServerKind::Forge => era < (1, 12, 0),
        _ => false,
    };
    if !is_mojangs {
        return None;
    }
    match era {
        (1, 7..=11, _) => Some(FROM_1_7),
        (1, 12..=16, _) => Some(FROM_1_12),
        (1, 17, _) | (1, 18, 0) => Some(Log4jFix::Flag),
        _ => None,
    }
}

/// Whether an old build of this kind and version can have the hole with nothing here
/// to close it. Only the newest build of the version is sure not to.
pub fn may_have_log4j_hole(kind: ServerKind, game: &str) -> bool {
    let had_it = log4j_era(game).is_some_and(|era| ((1, 7, 0)..=(1, 18, 0)).contains(&era));
    had_it && log4j_fix(kind, game).is_none()
}

/// The option for Java that closes the hole. The last one of a name counts, so it goes
/// after all others.
pub(crate) fn log4j_option(cfg: &ServerConfig) -> Option<String> {
    log4j_fix(cfg.kind, &cfg.game).map(|fix| match fix {
        Log4jFix::ConfigFile { name, .. } => format!("-Dlog4j.configurationFile={name}"),
        Log4jFix::Flag => "-Dlog4j2.formatMsgNoLookups=true".to_string(),
    })
}

/// Puts the file that `log4j_option` names into `dir`, if there is one, unless it is
/// there with these very bytes. Fails with nothing changed but a link that was there.
pub(crate) fn write_log4j_file(dir: &Path, cfg: &ServerConfig) -> Result<()> {
    let Some(Log4jFix::ConfigFile { name, text }) = log4j_fix(cfg.kind, &cfg.game) else {
        return Ok(());
    };
    let file = dir.join(name);
    if std::fs::symlink_metadata(&file).is_ok_and(|found| is_link(&found)) {
        // One to a folder cannot be replaced by a file. What it leads to stays. That
        // it cannot be removed shows below.
        let _ = std::fs::remove_dir(&file).or_else(|_| std::fs::remove_file(&file));
    } else if read_up_to(&file, text.len() as u64).is_ok_and(|found| found == text.as_bytes()) {
        return Ok(());
    }
    write_atomic(&file, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_print_as_the_console_is_read_and_look_nothing_up() {
        let texts = [FROM_1_7, FROM_1_12].map(|fix| match fix {
            Log4jFix::ConfigFile { text, .. } => text,
            Log4jFix::Flag => unreachable!(),
        });
        let count = |text: &str, part: &str| text.matches(part).count();
        for (text, message) in texts.into_iter().zip(["%msg%n", "%msg{nolookups}%n"]) {
            let line = format!("[%d{{HH:mm:ss}}] [%t/%level]: {message}\"");
            // On the console and in the file, and nothing is printed otherwise.
            assert_eq!(count(text, &line), 2, "{text}");
            assert_eq!(count(text, "%msg"), 2, "{text}");
            assert!(text.contains("fileName=\"logs/latest.log\""), "{text}");
        }
        let filter = r#"<RegexFilter regex="(?s).*\$\{.*" onMatch="DENY" onMismatch="NEUTRAL"/>"#;
        assert_eq!(count(texts[0], filter), 1);
    }
}
