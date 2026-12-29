//! The `options.txt` of a game folder that is new: how the friend plays in their
//! own game is taken over, and no more of it.

use std::path::Path;

use mcsm_core::store::read_up_to;

/// The name of the settings of the game, in its folder and in `.minecraft`.
pub(super) const FILE: &str = "options.txt";
/// More than the game writes there.
pub(super) const MAX: u64 = 1 << 20;
const MAX_LINE: usize = 4096;

/// What the game is not to ask a friend who was sent here: whether playing with
/// others is safe, and how it is to be read to them.
const SET: [(&str, &str); 2] = [
    ("skipMultiplayerWarning", "true"),
    ("onboardAccessibility", "false"),
];

/// How the keys begin that are taken over: the controls and the sounds.
const STARTS: [&str; 2] = ["key_", "soundCategory_"];
/// The other keys that are: the version they are written in, the rest of the
/// controls, the language, the sound and the picture.
const KEYS: &[&str] = &[
    "version",
    "mouseSensitivity",
    "invertYMouse",
    "mouseWheelSensitivity",
    "rawMouseInput",
    "discrete_mouse_scroll",
    "touchscreen",
    "toggleCrouch",
    "toggleSprint",
    "autoJump",
    "lang",
    "soundDevice",
    "showSubtitles",
    "directionalAudio",
    "fov",
    "fovEffectScale",
    "screenEffectScale",
    "darknessEffectScale",
    "glintSpeed",
    "glintStrength",
    "damageTiltStrength",
    "gamma",
    "renderDistance",
    "simulationDistance",
    "entityDistanceScaling",
    "guiScale",
    "particles",
    "maxFps",
    "graphicsMode",
    "ao",
    "prioritizeChunkUpdates",
    "biomeBlendRadius",
    "renderClouds",
    "fullscreen",
    "fullscreenResolution",
    "enableVsync",
    "bobView",
    "mipmapLevels",
    "entityShadows",
    "attackIndicator",
    "forceUnicodeFont",
    "highContrast",
];

fn key_of(line: &str) -> &str {
    line.split_once(':').map_or(line, |(key, _)| key)
}

fn is_taken_over(key: &str) -> bool {
    STARTS.iter().any(|start| key.starts_with(start)) || KEYS.contains(&key)
}

/// The settings of a new game folder: those the modpack brought, or else what
/// is taken over of the friend's own game, whose `.minecraft` is only read.
pub(super) fn made(of_pack: Option<&[u8]>, minecraft: Option<&Path>) -> Vec<u8> {
    let theirs = || {
        let file = minecraft?.join(FILE);
        read_up_to(&file, MAX).ok()
    };
    let (text, all) = match of_pack {
        Some(bytes) => (bytes.to_vec(), true),
        None => (theirs().unwrap_or_default(), false),
    };
    let text = String::from_utf8_lossy(&text);
    let lines = text.lines().map(|line| line.trim_end_matches('\r'));
    let lines = lines.filter(|line| !line.is_empty() && line.len() <= MAX_LINE);
    let is_set = |key: &str| SET.iter().any(|(set, _)| *set == key);
    let mut made: Vec<String> = lines
        .filter(|line| !is_set(key_of(line)) && (all || is_taken_over(key_of(line))))
        .map(str::to_string)
        .collect();
    made.extend(SET.iter().map(|(key, value)| format!("{key}:{value}")));
    made.push(String::new());
    made.join("\n").into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(bytes: &[u8]) -> Vec<String> {
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        text.lines().map(str::to_string).collect()
    }

    #[test]
    fn a_game_without_a_minecraft_of_the_friends_gets_only_what_is_set() {
        let dir = tempfile::tempdir().unwrap();
        let set = ["skipMultiplayerWarning:true", "onboardAccessibility:false"];
        assert_eq!(lines(&made(None, None)), set);
        // Nor where it has no settings yet.
        assert_eq!(lines(&made(None, Some(dir.path()))), set);
    }

    #[test]
    fn only_how_the_friend_plays_is_taken_over() {
        let dir = tempfile::tempdir().unwrap();
        let theirs = "version:4189\r\nkey_key.attack:key.mouse.left\r\nlang:ko_kr\r\n\
            lastServer:play.example\r\njoinedFirstServer:true\r\n\
            resourcePacks:[\"vanilla\",\"file/mine.zip\"]\r\nonboardAccessibility:true\r\n\
            soundCategory_music:0.0\r\nguiScale:3\r\ntutorialStep:none\r\n";
        std::fs::write(dir.path().join(FILE), theirs).unwrap();
        assert_eq!(
            lines(&made(None, Some(dir.path()))),
            [
                "version:4189",
                "key_key.attack:key.mouse.left",
                "lang:ko_kr",
                "soundCategory_music:0.0",
                "guiScale:3",
                "skipMultiplayerWarning:true",
                "onboardAccessibility:false"
            ]
        );
    }

    #[test]
    fn the_settings_of_a_modpack_stay_but_for_what_is_set() {
        let of_pack = b"lang:de_de\nskipMultiplayerWarning:false\nresourcePacks:[\"file/a.zip\"]";
        assert_eq!(
            lines(&made(Some(of_pack), None)),
            [
                "lang:de_de",
                "resourcePacks:[\"file/a.zip\"]",
                "skipMultiplayerWarning:true",
                "onboardAccessibility:false"
            ]
        );
    }
}
