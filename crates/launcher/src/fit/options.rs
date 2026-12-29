//! The `options.txt` of a game folder that is new: how the friend plays in their
//! own game is taken over, and no more of it. What of it the servers share
//! afterwards is in [`super::share`].

use std::path::Path;

use mcsm_core::store::read_up_to;

use super::share;
use crate::shown::Base;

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
    "invertXMouse",
    "toggleAttack",
    "toggleUse",
    "sprintWindow",
    "rotateWithMinecart",
    "allowCursorChanges",
    "quitShortcuts",
    "narratorHotkey",
    "lang",
    "soundDevice",
    "showSubtitles",
    "directionalAudio",
    "narrator",
    "musicFrequency",
    "musicToast",
    "showNowPlayingToast",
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
    // The picture of older and newer versions, each under its own name alone.
    "fancyGraphics",
    "clouds",
    "anisotropicFiltering",
    "graphicsPreset",
    "maxAnisotropyBit",
    "textureFiltering",
    "chunkSectionFadeInTime",
    "cutoutLeaves",
    "improvedFog",
    "improvedTransparency",
    "vignette",
    "weatherRadius",
    "cloudRange",
    "inactivityFpsLimit",
    "exclusiveFullscreen",
    "preferDXGIPresent",
    "debugGuiScale",
    "menuBackgroundBlurriness",
    "panoramaScrollSpeed",
    "highContrastBlockOutline",
    "hideLightningFlashes",
    "darkMojangStudiosBackground",
    "hideSplashTexts",
    "showAutosaveIndicator",
    "japaneseGlyphVariants",
];

fn key_of(line: &str) -> &str {
    line.split_once(':').map_or(line, |(key, _)| key)
}

pub(super) fn is_taken_over(key: &str) -> bool {
    STARTS.iter().any(|start| key.starts_with(start)) || KEYS.contains(&key)
}

/// Whether a key is the friend's also where a modpack brings its settings:
/// the language and the volumes. The controls and the picture are the pack's
/// then, which is made for them.
pub(super) fn is_the_friends(key: &str) -> bool {
    key == "lang" || key.starts_with("soundCategory_")
}

/// The lines of settings that can be read.
fn lines_of(bytes: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes);
    let lines = text.lines().map(|line| line.trim_end_matches('\r'));
    let lines = lines.filter(|line| !line.is_empty() && line.len() <= MAX_LINE);
    lines.map(str::to_string).collect()
}

/// The settings of a new game folder: what is taken over of the friend's own
/// game, whose `.minecraft` is only read. Where the modpack brought settings,
/// they are those, with the friend's language and volumes. Of the friend's comes only
/// what the game of the server reads, whose version `base` tells. Without a language there
/// it is that of `windows`: the game by itself begins in English.
pub(super) fn made(
    of_pack: Option<&[u8]>,
    minecraft: Option<&Path>,
    base: Option<&Base>,
    windows: Option<&str>,
) -> Vec<u8> {
    let theirs = minecraft.and_then(|folder| read_up_to(&folder.join(FILE), MAX).ok());
    let mut theirs = share::readable(lines_of(&theirs.unwrap_or_default()), base);
    if !theirs.iter().any(|line| key_of(line) == "lang") {
        let lang = windows.and_then(|windows| share::language(windows, base));
        theirs.extend(lang.map(|lang| format!("lang:{lang}")));
    }
    let is_set = |key: &str| SET.iter().any(|(set, _)| *set == key);
    let mut made: Vec<String> = match of_pack {
        Some(bytes) => {
            let mut made = lines_of(bytes);
            for line in theirs
                .into_iter()
                .filter(|line| is_the_friends(key_of(line)))
            {
                let key = key_of(&line).to_string();
                match made.iter_mut().find(|had| key_of(had) == key) {
                    Some(had) => *had = line,
                    None => made.push(line),
                }
            }
            made
        }
        None => {
            let taken = theirs.into_iter();
            taken.filter(|line| is_taken_over(key_of(line))).collect()
        }
    };
    made.retain(|line| !is_set(key_of(line)));
    share::not_newer(&mut made, base);
    made.extend(SET.iter().map(|(key, value)| format!("{key}:{value}")));
    made.push(String::new());
    made.join("\n").into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn made(of_pack: Option<&[u8]>, minecraft: Option<&Path>) -> Vec<u8> {
        super::made(of_pack, minecraft, Some(&base("1.21.4")), None)
    }

    fn base(game: &str) -> Base {
        (game.to_string(), None)
    }

    #[test]
    fn who_never_played_here_reads_the_game_in_the_language_of_windows() {
        let lang = |of_pack: Option<&[u8]>, minecraft: Option<&Path>, game: &str, windows: &str| {
            let made = super::made(of_pack, minecraft, Some(&base(game)), Some(windows));
            let lines = lines(&made).into_iter();
            lines
                .filter(|line| line.starts_with("lang:"))
                .collect::<Vec<_>>()
        };
        assert_eq!(lang(None, None, "1.21.4", "ko-KR"), ["lang:ko_kr"]);
        // As that version writes it.
        assert_eq!(lang(None, None, "1.11", "ko-KR"), ["lang:ko_kr"]);
        assert_eq!(lang(None, None, "1.10.2", "ko-KR"), ["lang:ko_KR"]);
        assert_eq!(lang(None, None, "26.4.1", "ja-JP"), ["lang:ja_jp"]);
        // One the game may not have is left to the game, as is one of nobody knows what.
        for unknown in ["en-US", "ii-CN", "ko", "", "x:y"] {
            assert_eq!(lang(None, None, "1.21.4", unknown), [""; 0], "{unknown}");
        }
        assert_eq!(lang(None, None, "of no number", "ko-KR"), [""; 0]);
        // It goes before that of the modpack, and after what the friend has chosen.
        let pack = b"lang:de_de\nfov:1.0\n";
        assert_eq!(lang(Some(pack), None, "1.21.4", "ko-KR"), ["lang:ko_kr"]);
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE), "version:4189\nlang:fr_fr\n").unwrap();
        for of_pack in [None, Some(&pack[..])] {
            let lang = lang(of_pack, Some(dir.path()), "1.21.4", "ko-KR");
            assert_eq!(lang, ["lang:fr_fr"]);
        }
    }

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
    fn with_the_settings_of_a_modpack_the_language_and_the_volumes_are_the_friends() {
        let dir = tempfile::tempdir().unwrap();
        let theirs = "version:4189\nkey_key.attack:key.mouse.left\nlang:ko_kr\n\
            soundCategory_music:0.0\nsoundCategory_master:0.4\nguiScale:3\nfov:0.5\n";
        std::fs::write(dir.path().join(FILE), theirs).unwrap();
        let of_pack = b"version:3955\nlang:de_de\nkey_key.attack:key.keyboard.x\n\
            soundCategory_music:1.0\nfov:1.0\n";
        assert_eq!(
            lines(&made(Some(of_pack), Some(dir.path()))),
            [
                "version:3955",
                "lang:ko_kr",
                "key_key.attack:key.keyboard.x",
                "soundCategory_music:0.0",
                "fov:1.0",
                "soundCategory_master:0.4",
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
