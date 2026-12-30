//! The settings of the game: the resource packs of a server are switched on, and
//! the controls, the language, the sound and the picture are the same on every
//! server.

use std::fs::{self, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use mcsm_launcher::fit::{after_games, before_start, fit, plan, take_away, turn};
use mcsm_launcher::own::{Change, Done, New, Turn};
use mcsm_link::{LoaderKind, Modpack, Pack, Place, Source};
use tokio_util::sync::CancellationToken;

use super::{Game, World, file, job, optional, pack, zipped};

const ONE: &str = "abcd1234-one";
const TWO: &str = "abcd1234-two";

/// One server of a world, with the version of its game.
#[derive(Clone)]
struct Server {
    game: Game,
    version: &'static str,
    loader: Option<LoaderKind>,
}

fn server(world: &World, name: &str, version: &'static str) -> Server {
    let mut game = world.game_of(name);
    game.base = Some((version.to_string(), None));
    Server {
        game,
        version,
        loader: None,
    }
}

impl Server {
    /// Fits and gets ready to be started, as [플레이] does.
    async fn start(&self, pack: &Pack) {
        let planned = plan(&self.game, pack, &CancellationToken::new())
            .await
            .unwrap();
        fit(&self.game, pack, planned, &job()).await.unwrap();
        self.ready(pack).await;
    }

    async fn ready(&self, pack: &Pack) {
        let turn = turn(&self.game.folder).await;
        before_start(&self.game, &turn, pack, self.version, self.loader).await;
    }

    fn file(&self) -> std::path::PathBuf {
        self.game.folder.join("options.txt")
    }

    fn text(&self) -> String {
        fs::read_to_string(self.file()).unwrap()
    }

    /// As the game writes it.
    fn writes(&self, text: &str) {
        fs::create_dir_all(&self.game.folder).unwrap();
        fs::write(self.file(), text).unwrap();
    }

    /// The game writes it with one line other than it was.
    fn changes(&self, key: &str, value: &str) {
        let start = format!("{key}:");
        let line = format!("{key}:{value}");
        let text = self.text();
        let mut lines: Vec<&str> = text.lines().collect();
        match lines.iter().position(|it| it.starts_with(&start)) {
            Some(at) => lines[at] = &line,
            None => lines.push(&line),
        }
        let text = lines.join("\n") + "\n";
        self.writes(&text);
    }

    fn value(&self, key: &str) -> Option<String> {
        let start = format!("{key}:");
        let text = self.text();
        let line = text.lines().rev().find_map(|it| it.strip_prefix(&start))?;
        Some(line.to_string())
    }

    fn list(&self, key: &str) -> Vec<String> {
        let value = self.value(key).unwrap_or_else(|| "[]".to_string());
        serde_json::from_str(&value).unwrap()
    }

    /// The packs that are on, each once: a new one is there a second time by its bare
    /// name, right after the first.
    fn packs(&self) -> Vec<String> {
        let mut packs: Vec<String> = Vec::new();
        for name in self.list("resourcePacks") {
            if packs.last() != Some(&format!("file/{name}")) {
                packs.push(name);
            }
        }
        packs
    }

    /// The packs the game itself has on when it starts, as its code since 1.13 takes the
    /// two lists. `fits` tells which are made for its version.
    fn on_in_the_game(&self, fits: impl Fn(&str) -> bool) -> Vec<String> {
        let mut anyway = self.list("incompatibleResourcePacks");
        let mut on: Vec<String> = Vec::new();
        for name in self.list("resourcePacks") {
            let id = match name.starts_with("file/") {
                true => name.clone(),
                false => format!("file/{name}"),
            };
            let listed = anyway.iter().position(|it| *it == name);
            match (fits(&id), listed) {
                (true, Some(at)) => drop(anyway.remove(at)),
                (false, None) => {}
                _ if on.contains(&id) => {}
                _ => on.push(id),
            }
        }
        on
    }
}

async fn ended(world: &World) {
    after_games(&world.dir.path().join("state"), |_| false).await;
}

/// The friend's own game.
fn theirs(world: &World, text: &str) {
    let folder = world.dir.path().join(".minecraft");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("options.txt"), text).unwrap();
}

fn look(world: &World, name: &str, bytes: &[u8]) -> mcsm_link::File {
    world.host(Place::ResourcePack, name, bytes)
}

fn of_project(world: &World, project: &str, name: &str, bytes: &[u8]) -> mcsm_link::File {
    let mut one = world.modrinth(Place::ResourcePack, name, bytes);
    if let Source::Modrinth {
        url, project: it, ..
    } = &mut one.from
    {
        let moved = url.replace("/proj/", &format!("/{project}/"));
        let sent = world.fake.web.lock().unwrap().remove(url.as_str());
        let mut web = world.fake.web.lock().unwrap();
        web.insert(moved.clone(), sent.unwrap());
        (*url, *it) = (moved, project.to_string());
    }
    one
}

fn strings(all: &[&str]) -> Vec<String> {
    all.iter().map(|it| it.to_string()).collect()
}

// The resource packs.

/// Does something with what the friend has of their own.
fn own(world: &World, one: &Server, change: Change) -> Done {
    let bin = world.dir.path().join("own-bin");
    fs::create_dir_all(&bin).unwrap();
    let to_bin = |file: &std::path::Path| {
        fs::rename(file, bin.join(file.file_name().unwrap())).unwrap();
        Ok(())
    };
    let base = (one.version.to_string(), None);
    mcsm_launcher::own::change(&one.game, Some(&base), None, change, Turn::Ours, &to_bin).unwrap()
}

fn new_pack(world: &World, name: &str) -> New {
    let file = world.dir.path().join(name);
    let mcmeta: &[u8] = br#"{"pack":{"pack_format":34,"description":""}}"#;
    fs::write(&file, zipped(&[("pack.mcmeta", mcmeta), (name, b"")])).unwrap();
    New {
        file,
        name: name.to_string(),
        known: None,
        along: false,
    }
}

#[tokio::test]
async fn a_pack_the_friend_puts_in_is_switched_on_once_as_those_of_the_server() {
    let world = World::new();
    let one = server(&world, ONE, "1.21.1");
    let list = pack(vec![look(&world, "a.zip", b"look a")]);
    one.start(&list).await;
    // One that was put there without the launcher is switched on in the game.
    fs::write(one.game.folder.join("resourcepacks/by-hand.zip"), "zip").unwrap();
    let put = Change::Put(Place::ResourcePack, vec![new_pack(&world, "mine.zip")]);
    let at = own(&world, &one, put).put[0].at.clone();
    one.ready(&list).await;
    assert_eq!(one.packs(), strings(&["file/a.zip", "file/mine.zip"]));

    // Off in the launcher and on again, it comes again.
    own(&world, &one, Change::Turn(at.clone(), false));
    one.ready(&list).await;
    assert_eq!(one.packs(), strings(&["file/a.zip"]));
    let done = own(&world, &one, Change::Turn(at, true));
    one.ready(&list).await;
    assert_eq!(one.packs(), strings(&["file/a.zip", "file/mine.zip"]));

    // Switched off in the game it stays so.
    one.changes("resourcePacks", r#"["file/a.zip"]"#);
    one.ready(&list).await;
    assert_eq!(one.packs(), strings(&["file/a.zip"]));
    let mut files = done.list.files.iter();
    let mine = files.find(|file| file.name == "mine.zip").unwrap();
    own(&world, &one, Change::TakeOut(mine.at.clone()));
    one.ready(&list).await;
    assert_eq!(one.packs(), strings(&["file/a.zip"]));
}

/// The game takes a pack that fits it out of the list of those that do not, and goes on
/// without it: it would be off for the first game.
#[tokio::test]
async fn a_pack_is_on_from_the_first_game_whether_it_is_made_for_its_version_or_not() {
    let world = World::new();
    let one = server(&world, ONE, "1.21.1");
    one.writes("version:3955\nresourcePacks:[\"file/mine.zip\"]\nincompatibleResourcePacks:[]\n");
    let a = look(&world, "a.zip", b"a");
    let b = look(&world, "b.zip", b"b");
    let mine = |id: &str| id == "file/mine.zip";

    one.start(&pack(vec![a.clone()])).await;
    let on = strings(&["file/mine.zip", "file/a.zip"]);
    assert_eq!(one.on_in_the_game(|_| true), on);
    assert_eq!(one.on_in_the_game(mine), on);

    // Another one beside it, and the first one gone.
    one.start(&pack(vec![a, b.clone()])).await;
    let on = strings(&["file/mine.zip", "file/a.zip", "file/b.zip"]);
    assert_eq!(one.on_in_the_game(|_| true), on);
    assert_eq!(one.on_in_the_game(mine), on);
    one.start(&pack(vec![b])).await;
    let on = strings(&["file/mine.zip", "file/b.zip"]);
    assert_eq!(one.on_in_the_game(|_| true), on);
    assert_eq!(one.on_in_the_game(mine), on);
    let left = one.list("resourcePacks");
    assert!(!left.iter().any(|name| name.contains("a.zip")), "{left:?}");

    // One that stands in both lists before the launcher comes, as in the settings of a
    // modpack or after a start that came to nothing.
    let two = server(&world, TWO, "1.21.1");
    two.writes(
        "version:3955\nresourcePacks:[\"file/c.zip\"]\nincompatibleResourcePacks:[\"file/c.zip\"]\n",
    );
    two.start(&pack(vec![look(&world, "c.zip", b"c")])).await;
    assert_eq!(two.on_in_the_game(|_| true), strings(&["file/c.zip"]));
    assert_eq!(two.on_in_the_game(|_| false), strings(&["file/c.zip"]));
}

#[tokio::test]
async fn a_pack_that_comes_is_switched_on_once_on_top_of_what_is_there() {
    let world = World::new();
    let one = server(&world, ONE, "1.21.1");
    one.writes(
        "version:3955\nresourcePacks:[\"vanilla\",\"file/mine.zip\"]\nincompatibleResourcePacks:[]\n\
         lastServer:x\n",
    );
    let list = pack(vec![
        look(&world, "b.zip", b"b"),
        look(&world, "a.zip", b"a"),
    ]);

    one.start(&list).await;

    let on = ["vanilla", "file/mine.zip", "file/b.zip", "file/a.zip"];
    assert_eq!(one.packs(), strings(&on));
    // So that the game keeps one that is made for another version of it.
    let kept = strings(&["file/b.zip", "file/a.zip"]);
    assert_eq!(one.list("incompatibleResourcePacks"), kept);
    let text = one.text();
    assert!(text.starts_with("version:3955\nresourcePacks:"), "{text}");
    assert!(text.contains("\nlastServer:x\n"), "{text}");

    // The friend switches one off in the game.
    one.changes("resourcePacks", "[\"vanilla\",\"file/b.zip\"]");
    ended(&world).await;
    one.start(&list).await;

    assert_eq!(one.packs(), strings(&["vanilla", "file/b.zip"]));
}

#[tokio::test]
async fn a_pack_the_friend_switched_on_beforehand_is_there_once() {
    let world = World::new();
    let one = server(&world, ONE, "1.21.1");
    one.writes("version:3955\nresourcePacks:[\"file/a.zip\",\"file/mine.zip\"]\n");

    one.start(&pack(vec![look(&world, "a.zip", b"a")])).await;

    assert_eq!(one.packs(), strings(&["file/a.zip", "file/mine.zip"]));
}

#[tokio::test]
async fn a_new_version_of_a_pack_takes_the_place_of_the_old_one() {
    let world = World::new();
    let one = server(&world, ONE, "1.21.1");
    one.writes("version:3955\nresourcePacks:[\"vanilla\"]\n");
    let first = pack(vec![
        of_project(&world, "faith", "Faithful-1.zip", b"one"),
        look(&world, "ui-v1.0.zip", b"ui one"),
    ]);
    one.start(&first).await;
    // The friend puts one of their own above, and switches the other off.
    one.changes(
        "resourcePacks",
        "[\"vanilla\",\"file/Faithful-1.zip\",\"file/mine.zip\"]",
    );
    one.changes("incompatibleResourcePacks", "[]");

    let next = pack(vec![
        of_project(&world, "faith", "Better-Faithful.zip", b"two"),
        look(&world, "ui-v1.1.zip", b"ui two"),
    ]);
    one.start(&next).await;

    let on = ["vanilla", "file/Better-Faithful.zip", "file/mine.zip"];
    assert_eq!(one.packs(), strings(&on));
    // It may be made for another version where the old one was not.
    let kept = strings(&["file/Better-Faithful.zip"]);
    assert_eq!(one.list("incompatibleResourcePacks"), kept);
}

#[tokio::test]
async fn a_pack_that_changes_under_its_name_stays_as_it_was() {
    let world = World::new();
    let one = server(&world, ONE, "1.21.1");
    one.writes("version:3955\nresourcePacks:[]\n");
    one.start(&pack(vec![
        look(&world, "on.zip", b"one"),
        look(&world, "off.zip", b"one off"),
    ]))
    .await;
    one.changes("resourcePacks", "[\"file/on.zip\"]");
    one.changes("incompatibleResourcePacks", "[]");

    one.start(&pack(vec![
        look(&world, "on.zip", b"two"),
        look(&world, "off.zip", b"two off"),
    ]))
    .await;

    assert_eq!(one.packs(), strings(&["file/on.zip"]));
    assert_eq!(
        one.list("incompatibleResourcePacks"),
        strings(&["file/on.zip"])
    );
}

#[tokio::test]
async fn a_pack_that_leaves_the_server_leaves_the_list_and_nothing_else_does() {
    let world = World::new();
    let one = server(&world, ONE, "1.21.1");
    let mine = "\"file/mine.zip\",\"file/say \\\"hi\\\" \\u0027x\\u0027.zip\"";
    one.writes(&format!("version:3955\nresourcePacks:[{mine}]\n"));
    let first = pack(vec![
        look(&world, "a.zip", b"a"),
        look(&world, "z.zip", b"z"),
    ]);
    one.start(&first).await;

    one.start(&pack(vec![look(&world, "z.zip", b"z")])).await;

    // What the friend put in is written as it was, to the letter.
    let line = one.value("resourcePacks").unwrap();
    assert_eq!(line, format!("[{mine},\"file/z.zip\",\"z.zip\"]"));
    assert_eq!(
        one.list("incompatibleResourcePacks"),
        strings(&["file/z.zip"])
    );
}

#[tokio::test]
async fn a_pack_turned_off_in_the_launcher_leaves_and_comes_back_switched_on() {
    let world = World::new();
    let mut one = server(&world, ONE, "1.21.1");
    one.writes("version:3955\nresourcePacks:[]\n");
    let list = pack(vec![optional(look(&world, "a.zip", b"a"))]);
    one.game.off = vec![(Place::ResourcePack, "a.zip".to_string())];
    one.start(&list).await;
    assert!(one.packs().is_empty());

    one.game.off.clear();
    one.start(&list).await;
    assert_eq!(one.packs(), strings(&["file/a.zip"]));

    one.game.off = vec![(Place::ResourcePack, "a.zip".to_string())];
    one.start(&list).await;
    assert!(one.packs().is_empty());
}

#[tokio::test]
async fn an_empty_list_of_packs_or_none_takes_them() {
    let world = World::new();
    for (name, line) in [(ONE, "resourcePacks:[]\n"), (TWO, "")] {
        let one = server(&world, name, "1.21.1");
        one.writes(&format!("version:3955\n{line}"));

        one.start(&pack(vec![look(&world, "a.zip", b"a")])).await;

        assert_eq!(one.packs(), strings(&["file/a.zip"]), "{name}");
    }
}

#[tokio::test]
async fn a_line_of_packs_that_is_no_list_stays_and_is_tried_again() {
    let world = World::new();
    let one = server(&world, ONE, "1.21.1");
    one.writes("version:3955\nresourcePacks:[\"file/mine.zip\",\n");
    let list = pack(vec![look(&world, "a.zip", b"a")]);

    one.start(&list).await;

    let text = one.text();
    assert!(
        text.contains("resourcePacks:[\"file/mine.zip\",\n"),
        "{text}"
    );
    one.changes("resourcePacks", "[\"file/mine.zip\"]");
    one.start(&list).await;
    assert_eq!(one.packs(), strings(&["file/mine.zip", "file/a.zip"]));
}

#[tokio::test]
async fn names_with_spaces_korean_letters_and_quotation_marks_are_listed() {
    let world = World::new();
    let one = server(&world, ONE, "1.21.1");
    one.writes("version:3955\nresourcePacks:[\"file/내 팩.zip\"]\n");
    let name = "한글 팩 'Bob' “new” (16x).zip";
    let list = pack(vec![look(&world, name, b"a")]);

    one.start(&list).await;

    let on = strings(&["file/내 팩.zip", &format!("file/{name}")]);
    assert_eq!(one.packs(), on);
    // What the game writes back is the same pack.
    let written = serde_json::to_string(&on).unwrap();
    one.changes("resourcePacks", &written);
    one.start(&list).await;
    assert_eq!(one.packs(), on);
    // And what is added reads the same in any code page.
    one.writes("version:3955\nresourcePacks:[]\n");
    one.start(&pack(vec![look(&world, "새 팩.zip", b"n")]))
        .await;
    assert!(one.value("resourcePacks").unwrap().is_ascii());
    assert_eq!(one.packs(), strings(&["file/새 팩.zip"]));
}

#[tokio::test]
async fn before_1_13_a_pack_is_listed_by_its_name_alone() {
    let world = World::new();
    let one = server(&world, ONE, "1.12.2");
    one.writes("version:1343\nresourcePacks:[\"mine.zip\"]\n");

    one.start(&pack(vec![look(&world, "a.zip", b"a")])).await;

    assert_eq!(one.packs(), strings(&["mine.zip", "a.zip"]));
    assert_eq!(one.list("incompatibleResourcePacks"), strings(&["a.zip"]));
}

#[tokio::test]
async fn of_a_version_that_is_not_known_no_pack_is_listed() {
    let world = World::new();
    let one = server(&world, ONE, "17w06a");
    one.writes("version:3815\nresourcePacks:[]\n");

    one.start(&pack(vec![look(&world, "a.zip", b"a")])).await;

    assert!(one.packs().is_empty());
}

#[tokio::test]
async fn a_shader_is_only_laid_and_may_be_left_out_whatever_the_list_says() {
    let world = World::new();
    let mut one = server(&world, ONE, "1.21.1");
    one.writes("version:3955\nresourcePacks:[]\n");
    let list = pack(vec![world.host(Place::Shader, "shade.zip", b"shade")]);

    one.start(&list).await;

    let shade = one.game.folder.join("shaderpacks/shade.zip");
    assert!(shade.exists());
    assert_eq!(one.text(), "version:3955\nresourcePacks:[]\n");
    one.game.off = vec![(Place::Shader, "shade.zip".to_string())];
    one.start(&list).await;
    assert!(!shade.exists());
}

#[tokio::test]
async fn a_folder_that_was_taken_away_gets_its_packs_switched_on_again() {
    let world = World::new();
    let one = server(&world, ONE, "1.21.1");
    let list = pack(vec![look(&world, "a.zip", b"a")]);
    one.start(&list).await;
    one.changes("resourcePacks", "[]");
    one.changes("lang", "de_de");

    take_away(&one.game, |folder| {
        fs::remove_dir_all(folder).unwrap();
        Ok(())
    })
    .await
    .unwrap();
    one.start(&list).await;

    assert_eq!(one.packs(), strings(&["file/a.zip"]));
    // What was changed there was taken before it went.
    assert_eq!(one.value("lang").unwrap(), "de_de");
}

// What the servers share.

#[tokio::test]
async fn what_is_changed_on_one_server_is_so_on_the_others() {
    let world = World::new();
    theirs(
        &world,
        "version:3955\nkey_key.jump:key.keyboard.space\nkey_key.sneak:key.keyboard.left.shift\n\
         lang:ko_kr\nfov:0.0\n",
    );
    let (one, two) = (server(&world, ONE, "1.21.1"), server(&world, TWO, "1.20.1"));
    let list = pack(Vec::new());
    let list_two = list.clone();
    one.start(&list).await;
    one.changes("key_key.jump", "key.keyboard.j");
    ended(&world).await;

    two.start(&list_two).await;
    assert_eq!(two.value("key_key.jump").unwrap(), "key.keyboard.j");
    two.changes("fov", "0.5");
    two.changes("soundCategory_music", "0.25");
    ended(&world).await;

    one.start(&list).await;
    assert_eq!(one.value("key_key.jump").unwrap(), "key.keyboard.j");
    assert_eq!(one.value("fov").unwrap(), "0.5");
    assert_eq!(one.value("soundCategory_music").unwrap(), "0.25");
    assert_eq!(one.value("lang").unwrap(), "ko_kr");
    assert_eq!(one.value("version").unwrap(), "3955");
    assert_eq!(one.value("skipMultiplayerWarning").unwrap(), "true");
    // Only the friend's own game is as it was.
    let official = world.dir.path().join(".minecraft/options.txt");
    let official = fs::read_to_string(official).unwrap();
    assert!(official.contains("key.keyboard.space"));
}

#[tokio::test]
async fn a_new_game_gets_of_the_friends_only_what_its_version_reads() {
    let new = "version:4189\nkey_key.jump:key.keyboard.x\nlang:ko_kr\nfov:0.5\n\
               fullscreenResolution:2560x1440@165:24\nao:true\n";
    let old = "version:1343\nkey_key.jump:45\nlang:ko_kr\nfov:0.5\nao:2\n";
    let oldest = "key_key.jump:45\nlang:ko_KR\nfov:0.5\n";
    let of_new = [
        "version",
        "key_key.jump",
        "lang",
        "fullscreenResolution",
        "ao",
    ];
    let of_old = ["version", "key_key.jump", "lang", "ao"];
    // What they have, the version of the server, and what of it is there beside `fov`.
    let all: [(&str, &str, &[&str]); 8] = [
        (new, "1.21.1", &of_new),
        (
            new,
            "1.17.1",
            &["version", "key_key.jump", "lang", "fullscreenResolution"],
        ),
        // Its keys are numbers, and its names of languages have large letters.
        (new, "1.10.2", &[]),
        (new, "1.12.2", &["lang"]),
        (new, "26.3", &["version", "key_key.jump", "lang", "ao"]),
        (old, "1.21.1", &["lang"]),
        (old, "1.12.2", &of_old),
        (oldest, "1.8.9", &["key_key.jump", "lang"]),
    ];
    for (has, version, gets) in all {
        let world = World::new();
        theirs(&world, has);
        let one = server(&world, ONE, version);
        let (list, job) = (pack(Vec::new()), job());
        let planned = plan(&one.game, &list, &job.cancel).await.unwrap();
        fit(&one.game, &list, planned, &job).await.unwrap();
        let text = one.text();
        let is_set = |key: &str| ["skipMultiplayerWarning", "onboardAccessibility"].contains(&key);
        let keys = text.lines().map(|line| line.split_once(':').unwrap().0);
        let mut found: Vec<&str> = keys.filter(|key| !is_set(key)).collect();
        let mut gets = [gets, &["fov"]].concat();
        found.sort_unstable();
        gets.sort_unstable();
        assert_eq!(found, gets, "{version}: {has}");
    }
}

#[tokio::test]
async fn what_the_game_writes_by_itself_does_not_win_over_what_the_friend_chose() {
    let world = World::new();
    let (one, two) = (server(&world, ONE, "1.21.1"), server(&world, TWO, "1.21.1"));
    let list = pack(Vec::new());
    one.start(&list).await;
    one.changes("fov", "0.0");
    ended(&world).await;
    // The friend changes it at the next game.
    one.start(&list).await;
    one.changes("fov", "0.7");
    ended(&world).await;
    // A game whose file has nothing yet writes its defaults.
    two.writes("");
    two.start(&list).await;
    assert_eq!(two.value("fov").unwrap(), "0.7");
    two.changes("guiScale", "0");
    ended(&world).await;

    one.start(&list).await;

    assert_eq!(one.value("fov").unwrap(), "0.7");
}

#[tokio::test]
async fn of_a_server_of_a_modpack_only_the_language_and_the_volumes_are_shared() {
    let world = World::new();
    let (plain, modded) = (server(&world, ONE, "1.21.1"), server(&world, TWO, "1.21.1"));
    let list = pack(Vec::new());
    plain.start(&list).await;
    plain.changes("key_key.jump", "key.keyboard.j");
    plain.changes("lang", "ko_kr");
    plain.changes("soundCategory_master", "0.4");
    ended(&world).await;

    let bytes = super::mrpack(serde_json::json!([]), &[]);
    let modpack = file(Place::Mod, "p.mrpack", &bytes, Source::Host);
    world
        .fake
        .host
        .lock()
        .unwrap()
        .insert(modpack.sha512, bytes);
    let of_pack = Pack {
        modpack: Some(Modpack {
            title: "p".to_string(),
            number: None,
            size: modpack.size,
            sha512: modpack.sha512,
            must: false,
            from: Source::Host,
        }),
        ..pack(Vec::new())
    };
    modded.writes("version:3955\nkey_key.jump:key.keyboard.x\nfov:1.0\n");
    modded.start(&of_pack).await;

    assert_eq!(modded.value("key_key.jump").unwrap(), "key.keyboard.x");
    assert_eq!(modded.value("fov").unwrap(), "1.0");
    assert_eq!(modded.value("lang").unwrap(), "ko_kr");
    assert_eq!(modded.value("soundCategory_master").unwrap(), "0.4");
    modded.changes("key_key.jump", "key.keyboard.y");
    modded.changes("fov", "0.9");
    modded.changes("lang", "ja_jp");
    ended(&world).await;

    plain.start(&list).await;
    assert_eq!(plain.value("key_key.jump").unwrap(), "key.keyboard.j");
    assert_eq!(plain.value("fov"), None);
    assert_eq!(plain.value("lang").unwrap(), "ja_jp");
}

#[tokio::test]
async fn the_settings_of_newer_versions_are_shared_too() {
    let picture = [
        ("graphicsPreset", "\"custom\""),
        ("fancyGraphics", "false"),
        ("clouds", "false"),
        ("anisotropicFiltering", "4"),
        ("maxAnisotropyBit", "3"),
        ("textureFiltering", "2"),
        ("chunkSectionFadeInTime", "0.0"),
        ("cutoutLeaves", "false"),
        ("improvedFog", "false"),
        ("improvedTransparency", "true"),
        ("vignette", "false"),
        ("weatherRadius", "5"),
        ("cloudRange", "64"),
        ("inactivityFpsLimit", "\"minimized\""),
        ("exclusiveFullscreen", "true"),
        ("preferDXGIPresent", "true"),
        ("debugGuiScale", "1"),
        ("menuBackgroundBlurriness", "0"),
        ("panoramaScrollSpeed", "0.5"),
        ("highContrastBlockOutline", "true"),
        ("hideLightningFlashes", "true"),
        ("darkMojangStudiosBackground", "true"),
        ("hideSplashTexts", "true"),
        ("showAutosaveIndicator", "false"),
        ("japaneseGlyphVariants", "true"),
    ];
    // Those of the controls and of the sound that newer versions brought.
    let played = [
        ("invertXMouse", "true"),
        ("toggleAttack", "true"),
        ("toggleUse", "true"),
        ("sprintWindow", "3"),
        ("rotateWithMinecart", "true"),
        ("allowCursorChanges", "false"),
        ("quitShortcuts", "false"),
        ("narrator", "1"),
        ("narratorHotkey", "false"),
        ("musicFrequency", "\"CONSTANT\""),
        ("musicToast", "\"pause\""),
        ("showNowPlayingToast", "true"),
    ];
    // Those of one PC's folder or of one server.
    let own = [
        ("preferredGraphicsBackend", "\"opengl\""),
        ("lastServer", "play.example"),
        ("startedCleanly", "false"),
        ("telemetryOptInExtra", "true"),
        ("tutorialStep", "none"),
        ("joinedFirstServer", "true"),
        ("overrideWidth", "800"),
    ];
    let world = World::new();
    let (one, two) = (server(&world, ONE, "26.4"), server(&world, TWO, "26.4"));
    let list = pack(Vec::new());
    one.start(&list).await;
    for (key, value) in picture.iter().chain(&played).chain(&own) {
        one.changes(key, value);
    }
    ended(&world).await;

    two.start(&list).await;

    for (key, value) in picture.into_iter().chain(played) {
        assert_eq!(two.value(key).as_deref(), Some(value), "{key}");
    }
    for (key, _) in own {
        assert_eq!(two.value(key), None, "{key}");
    }
}

#[tokio::test]
async fn a_resolution_that_is_gone_says_nothing_to_the_others() {
    let world = World::new();
    let (one, two) = (server(&world, ONE, "1.21.1"), server(&world, TWO, "1.21.1"));
    let old = server(&world, "abcd1234-old", "1.12.2");
    let list = pack(Vec::new());
    one.writes("version:3955\n");
    one.start(&list).await;
    one.changes("fullscreenResolution", "2560x1440@165:24");
    ended(&world).await;
    two.writes("version:3955\n");
    two.start(&list).await;
    assert_eq!(
        two.value("fullscreenResolution").unwrap(),
        "2560x1440@165:24"
    );
    // A game that does not know it leaves it out, which says nothing.
    old.writes("version:1343\nfullscreenResolution:800x600@60:24\n");
    ended(&world).await;
    old.start(&list).await;
    old.writes("version:1343\n");
    ended(&world).await;
    one.start(&list).await;
    assert!(one.value("fullscreenResolution").is_some());
    ended(&world).await;

    // Set to "Current", the game writes no line, and none is there in a file that was
    // cut short.
    two.start(&list).await;
    two.writes("version:3955\n");
    ended(&world).await;
    one.start(&list).await;
    assert!(one.value("fullscreenResolution").is_some());
    // There it stays as the friend has it, until they choose one.
    for _ in 0..2 {
        two.start(&list).await;
        assert_eq!(two.value("fullscreenResolution"), None);
        ended(&world).await;
    }
    two.start(&list).await;
    two.changes("fullscreenResolution", "1920x1080@60:24");
    ended(&world).await;
    for game in [&one, &two] {
        game.start(&list).await;
        let now = game.value("fullscreenResolution");
        assert_eq!(now.as_deref(), Some("1920x1080@60:24"));
    }
}

#[tokio::test]
async fn an_option_that_is_missing_or_empty_is_no_wish() {
    let world = World::new();
    let (one, two) = (server(&world, ONE, "1.21.1"), server(&world, TWO, "1.21.1"));
    let list = pack(Vec::new());
    let set = [("lang", "ko_kr"), ("soundCategory_music", "0.5")];
    one.writes("version:3955\n");
    one.start(&list).await;
    for (key, value) in set {
        one.changes(key, value);
    }
    ended(&world).await;
    // Cut short after these, at the end of a line.
    one.start(&list).await;
    one.writes("version:3955\nlang:\nsoundCategory_music:\n");
    ended(&world).await;
    two.writes("version:3955\n");
    two.start(&list).await;
    for (key, value) in set {
        assert_eq!(two.value(key).as_deref(), Some(value), "{key}");
    }
}

#[tokio::test]
async fn values_go_only_between_games_that_write_them_alike() {
    let world = World::new();
    let new = server(&world, ONE, "1.21.1");
    let old = server(&world, TWO, "1.10.2");
    let other_old = server(&world, "abcd1234-old", "1.8.9");
    let list = pack(Vec::new());
    new.start(&list).await;
    new.changes("key_key.jump", "key.keyboard.j");
    new.changes("lang", "ko_kr");
    new.changes("ao", "false");
    new.changes("renderClouds", "\"fast\"");
    new.changes("fov", "0.5");
    ended(&world).await;

    old.writes("version:512\nkey_key.jump:57\nlang:en_US\nao:2\nrenderClouds:true\n");
    old.start(&list).await;

    assert_eq!(old.value("key_key.jump").unwrap(), "57");
    assert_eq!(old.value("lang").unwrap(), "en_US");
    assert_eq!(old.value("ao").unwrap(), "2");
    assert_eq!(old.value("renderClouds").unwrap(), "true");
    assert_eq!(old.value("fov").unwrap(), "0.5");
    old.changes("key_key.jump", "36");
    old.changes("lang", "ko_KR");
    // Nothing that the older game does not write so is taken from it.
    old.changes("key_key.sneak", "key.keyboard.x");
    ended(&world).await;

    other_old.writes("key_key.jump:57\nlang:en_US\n");
    other_old.start(&list).await;
    assert_eq!(other_old.value("key_key.jump").unwrap(), "36");
    assert_eq!(other_old.value("lang").unwrap(), "ko_KR");

    new.start(&list).await;
    assert_eq!(new.value("key_key.jump").unwrap(), "key.keyboard.j");
    assert_eq!(new.value("lang").unwrap(), "ko_kr");
    assert_eq!(new.value("renderClouds").unwrap(), "\"fast\"");
    assert_eq!(new.value("key_key.sneak"), None);
}

#[tokio::test]
async fn keys_with_a_second_key_held_go_only_to_the_loaders_that_know_them() {
    let world = World::new();
    let mut forge = server(&world, ONE, "1.21.1");
    forge.loader = Some(LoaderKind::NeoForge);
    let fabric = server(&world, TWO, "1.21.1");
    let list = pack(Vec::new());
    fabric.start(&list).await;
    fabric.changes("key_key.drop", "key.keyboard.q");
    ended(&world).await;
    forge.start(&list).await;
    assert_eq!(forge.value("key_key.drop").unwrap(), "key.keyboard.q");
    forge.changes("key_key.drop", "key.keyboard.r:CONTROL");
    ended(&world).await;

    let another = server(&world, "abcd1234-new", "1.21.1");
    another.start(&list).await;
    assert_eq!(another.value("key_key.drop").unwrap(), "key.keyboard.q");
    ended(&world).await;
    forge.start(&list).await;
    assert_eq!(
        forge.value("key_key.drop").unwrap(),
        "key.keyboard.r:CONTROL"
    );
}

#[tokio::test]
async fn a_key_without_a_name_does_not_go_where_it_is_numbered_otherwise() {
    let world = World::new();
    let before = server(&world, ONE, "1.21.1");
    let after = server(&world, TWO, "26.3");
    let list = pack(Vec::new());
    after.writes("version:5000\nkey_key.jump:key.keyboard.space\n");
    after.start(&list).await;
    ended(&world).await;
    before.start(&list).await;
    before.changes("key_key.jump", "scancode.99");
    before.changes("key_key.drop", "key.keyboard.g");
    ended(&world).await;

    after.start(&list).await;

    assert_eq!(after.value("key_key.jump").unwrap(), "key.keyboard.space");
    assert_eq!(after.value("key_key.drop").unwrap(), "key.keyboard.g");
}

#[tokio::test]
async fn a_file_without_a_version_is_given_one_before_the_names_of_keys() {
    let world = World::new();
    let one = server(&world, ONE, "1.21.1");
    let two = server(&world, TWO, "1.21.1");
    let list = pack(Vec::new());
    one.start(&list).await;
    one.changes("key_key.jump", "key.keyboard.j");
    ended(&world).await;

    two.start(&list).await;

    // Without it the game takes the file for one with the numbers of old.
    let text = two.text();
    assert!(text.starts_with("version:1519\n"), "{text}");
    assert_eq!(two.value("key_key.jump").unwrap(), "key.keyboard.j");
}

#[tokio::test]
async fn no_name_of_a_key_goes_among_numbers_the_game_has_yet_to_turn_into_names() {
    let world = World::new();
    let (one, two) = (server(&world, ONE, "1.21.1"), server(&world, TWO, "1.21.1"));
    let list = pack(Vec::new());
    one.start(&list).await;
    one.changes("key_key.jump", "key.keyboard.j");
    one.changes("fov", "0.5");
    ended(&world).await;
    // As a new folder is made of the game of a friend who last played 1.12.
    for old in ["version:1343\nkey_key.sneak:42\n", "key_key.sneak:42\n"] {
        two.writes(old);

        two.start(&list).await;

        assert_eq!(two.value("key_key.jump"), None, "{old}");
        assert_eq!(two.value("fov").unwrap(), "0.5", "{old}");
        assert!(two.text().starts_with(old), "{old}");
        ended(&world).await;
    }
}

#[tokio::test]
async fn what_changed_while_the_launcher_was_away_is_made_up_for_before_the_next_game() {
    let world = World::new();
    let (one, two) = (server(&world, ONE, "1.21.1"), server(&world, TWO, "1.21.1"));
    let list = pack(Vec::new());
    one.writes("version:3955\nfov:0.0\n");
    one.start(&list).await;
    one.changes("fov", "0.5");
    // Nothing told that the game has ended.

    two.start(&list).await;

    assert_eq!(two.value("fov").unwrap(), "0.5");
}

#[tokio::test]
async fn what_is_made_up_for_late_does_not_win_over_what_is_newer() {
    let world = World::new();
    let (one, two) = (server(&world, ONE, "1.21.1"), server(&world, TWO, "1.21.1"));
    let list = pack(Vec::new());
    one.writes("version:3955\nfov:0.0\nlang:en_us\n");
    one.start(&list).await;
    one.changes("fov", "0.2");
    one.changes("lang", "ko_kr");
    let open = OpenOptions::new().write(true).open(one.file()).unwrap();
    let earlier = SystemTime::now() - Duration::from_secs(3600);
    open.set_modified(earlier).unwrap();
    drop(open);
    // Held by another program when the next game starts.
    let held = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(one.file())
        .unwrap();
    two.writes("version:3955\nfov:0.0\n");
    two.start(&list).await;
    two.changes("fov", "0.9");
    ended(&world).await;
    drop(held);
    ended(&world).await;

    two.start(&list).await;

    assert_eq!(two.value("fov").unwrap(), "0.9");
    assert_eq!(two.value("lang").unwrap(), "ko_kr");
}

#[tokio::test]
async fn nothing_is_written_or_read_while_a_game_runs_there() {
    let world = World::new();
    let one = server(&world, ONE, "1.21.1");
    one.writes("version:3955\nresourcePacks:[]\n");
    let list = pack(vec![look(&world, "a.zip", b"a")]);
    one.start(&pack(Vec::new())).await;
    let planned = plan(&one.game, &list, &CancellationToken::new())
        .await
        .unwrap();
    fit(&one.game, &list, planned, &job()).await.unwrap();
    let before = one.text();
    world.fake.runs.store(true, Ordering::SeqCst);

    one.ready(&list).await;

    assert_eq!(one.text(), before);
}

#[tokio::test]
async fn lines_and_their_ends_stay_as_they_are() {
    let world = World::new();
    let (one, two) = (server(&world, ONE, "1.21.1"), server(&world, TWO, "1.21.1"));
    let list = pack(Vec::new());
    one.writes("version:3955\nfov:0.0\n");
    one.start(&list).await;
    one.changes("fov", "0.5");
    ended(&world).await;
    two.writes("version:3955\r\nsomething new\r\n\r\nfov:0.1\r\nother:a:b\r\n");

    two.start(&list).await;

    let now = "version:3955\r\nsomething new\r\n\r\nfov:0.5\r\nother:a:b\r\n";
    assert_eq!(two.text(), now);
}

#[tokio::test]
async fn a_file_that_cannot_be_used_stops_no_game_and_is_left_as_it_is() {
    let world = World::new();
    let one = server(&world, ONE, "1.21.1");
    let list = pack(vec![look(&world, "a.zip", b"a")]);
    one.start(&pack(Vec::new())).await;
    let planned = plan(&one.game, &list, &CancellationToken::new())
        .await
        .unwrap();
    fit(&one.game, &list, planned, &job()).await.unwrap();

    let long = format!("version:3955\n{}", "x:1\n".repeat(300_000)).into_bytes();
    let torn = vec![0; 100];
    for bytes in [long, torn] {
        fs::write(one.file(), &bytes).unwrap();
        one.ready(&list).await;
        ended(&world).await;
        assert!(fs::read(one.file()).unwrap() == bytes);
    }

    let whole = b"version:3955\nresourcePacks:[]\n".to_vec();
    fs::write(one.file(), &whole).unwrap();
    let held = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(one.file())
        .unwrap();
    one.ready(&list).await;
    drop(held);
    assert_eq!(fs::read(one.file()).unwrap(), whole);

    let mut rights = fs::metadata(one.file()).unwrap().permissions();
    rights.set_readonly(true);
    fs::set_permissions(one.file(), rights.clone()).unwrap();
    one.ready(&list).await;
    assert_eq!(fs::read(one.file()).unwrap(), whole);
    assert!(fs::metadata(one.file()).unwrap().permissions().readonly());
    #[expect(clippy::permissions_set_readonly_false, reason = "for Windows alone")]
    rights.set_readonly(false);
    fs::set_permissions(one.file(), rights).unwrap();

    one.ready(&list).await;
    assert_eq!(one.packs(), strings(&["file/a.zip"]));
}

#[tokio::test]
async fn a_damaged_file_of_the_launchers_is_kept_aside_and_sharing_goes_on() {
    let world = World::new();
    let (one, two) = (server(&world, ONE, "1.21.1"), server(&world, TWO, "1.21.1"));
    let list = pack(Vec::new());
    let shared = world.dir.path().join("state/shared-options.json");
    fs::write(&shared, b"{ torn").unwrap();
    one.writes("version:3955\nfov:0.0\n");
    one.start(&list).await;
    one.changes("fov", "0.5");
    ended(&world).await;

    two.start(&list).await;

    assert_eq!(two.value("fov").unwrap(), "0.5");
    let aside = world.dir.path().join("state/shared-options.json.damaged");
    assert_eq!(fs::read(aside).unwrap(), b"{ torn");
}

// What could not be taken over stays noted.

fn shared_is_only_read(world: &World, only_read: bool) {
    let file = world.dir.path().join("state/shared-options.json");
    let mut rights = fs::metadata(&file).unwrap().permissions();
    rights.set_readonly(only_read);
    fs::set_permissions(&file, rights).unwrap();
}

#[tokio::test]
async fn what_could_not_be_taken_stays_noted_and_nothing_shared_is_written_over_it() {
    let world = World::new();
    let (one, two) = (server(&world, ONE, "1.21.1"), server(&world, TWO, "1.21.1"));
    let list = pack(Vec::new());
    one.writes("version:3955\nfov:0.0\n");
    one.start(&list).await;
    one.changes("fov", "0.5");
    ended(&world).await;
    one.start(&list).await;
    one.changes("fov", "0.9");
    shared_is_only_read(&world, true);
    ended(&world).await;

    // The game starts as always, and keeps what the friend chose there.
    one.start(&list).await;
    assert_eq!(one.value("fov").unwrap(), "0.9");
    ended(&world).await;
    shared_is_only_read(&world, false);
    two.start(&list).await;

    assert_eq!(two.value("fov").unwrap(), "0.9");
}

#[tokio::test]
async fn a_folder_that_goes_to_the_bin_leaves_what_could_not_be_taken_noted() {
    let world = World::new();
    theirs(&world, "version:3955\nfov:0.1\n");
    let (one, two) = (server(&world, ONE, "1.21.1"), server(&world, TWO, "1.21.1"));
    let list = pack(Vec::new());
    one.start(&list).await;
    one.changes("fov", "0.5");
    ended(&world).await;
    one.start(&list).await;
    one.changes("fov", "0.9");
    shared_is_only_read(&world, true);
    take_away(&one.game, |folder| {
        fs::remove_dir_all(folder).unwrap();
        Ok(())
    })
    .await
    .unwrap();

    // A new folder there says nothing of the one that went.
    one.start(&list).await;
    shared_is_only_read(&world, false);
    ended(&world).await;
    two.start(&list).await;

    assert_eq!(two.value("fov").unwrap(), "0.9");
}

#[tokio::test]
async fn a_file_that_was_cut_is_taken_over_by_none() {
    let world = World::new();
    let (one, two) = (server(&world, ONE, "1.21.1"), server(&world, TWO, "1.21.1"));
    let list = pack(Vec::new());
    one.writes("version:3955\nsoundCategory_music:0.8\n");
    one.start(&list).await;
    one.changes("soundCategory_music", "0.7");
    ended(&world).await;
    one.start(&list).await;
    // Broken off in the middle of its last line.
    one.writes("version:3955\nsoundCategory_music:0");
    ended(&world).await;

    one.start(&list).await;

    assert_eq!(one.text(), "version:3955\nsoundCategory_music:0");
    two.start(&list).await;
    assert_eq!(two.value("soundCategory_music").unwrap(), "0.7");
}

#[tokio::test]
async fn what_a_game_writes_over_a_cut_file_is_not_taken_for_the_friends_change() {
    let world = World::new();
    let (one, two) = (server(&world, ONE, "1.21.1"), server(&world, TWO, "1.21.1"));
    let list = pack(Vec::new());
    let whole = "version:3955\nfov:0.0\nlang:ko_kr\n";
    one.writes(whole);
    one.start(&list).await;
    one.changes("fov", "0.7");
    ended(&world).await;
    one.start(&list).await;
    one.writes("version:3955\nfov:0.0");
    ended(&world).await;
    // The next game starts with the cut file, and writes its defaults whole.
    one.start(&list).await;
    one.writes(whole);
    ended(&world).await;

    two.start(&list).await;

    assert_eq!(two.value("fov").unwrap(), "0.7");
    // A change the friend makes later is shared again.
    one.start(&list).await;
    assert_eq!(one.value("fov").unwrap(), "0.7");
    one.changes("fov", "0.3");
    ended(&world).await;
    two.start(&list).await;
    assert_eq!(two.value("fov").unwrap(), "0.3");
}

#[tokio::test]
async fn after_a_cut_file_the_packs_are_on_as_they_were_noted_before_it() {
    const SIZE: &str = "1920x1080@60:24";
    let world = World::new();
    let one = server(&world, ONE, "1.21.1");
    let list = pack(vec![
        look(&world, "a.zip", b"a"),
        look(&world, "b.zip", b"b"),
    ]);
    one.start(&list).await;
    // The friend switches one off, and chooses a resolution.
    one.changes("resourcePacks", r#"["file/a.zip"]"#);
    one.changes("fullscreenResolution", SIZE);
    ended(&world).await;
    one.start(&list).await;
    one.writes("version:3955\nfov:0");
    ended(&world).await;
    // The next game starts with the cut file, and writes its defaults whole.
    one.start(&list).await;
    one.writes("version:3955\nresourcePacks:[\"vanilla\"]\nincompatibleResourcePacks:[]\n");
    ended(&world).await;

    one.start(&list).await;

    assert_eq!(one.packs(), strings(&["file/a.zip"]));
    let anyway = one.list("incompatibleResourcePacks");
    assert!(anyway.contains(&"file/a.zip".to_string()), "{anyway:?}");
    assert_eq!(one.value("fullscreenResolution").unwrap(), SIZE);
    // What is switched off after that stays so.
    one.changes("resourcePacks", "[]");
    ended(&world).await;
    one.start(&list).await;
    assert_eq!(one.packs(), strings(&[]));
}

#[tokio::test]
async fn at_the_first_fitting_the_marker_is_never_newer_than_the_game() {
    // What the friend's own game names, the game of the server, and what is named there.
    let all: [(&str, &str, Option<&str>); 9] = [
        ("4189", "1.21.1", Some("3955")),
        ("3955", "1.20.1", Some("3465")),
        ("4671", "26.3", Some("4671")),
        // An older one stays: by it the game turns what is older.
        ("3465", "1.21.1", Some("3465")),
        // Of no release that is known: the number of one that was out before.
        ("9999", "99.1", Some("5141")),
        ("4189", "1.21.2-pre1", Some("3955")),
        ("4189", "24w14a", Some("3700")),
        ("1139", "1.12.2", Some("1139")),
        // Before 1.9 there was none.
        ("1343", "1.8.9", None),
    ];
    for (theirs_names, version, named) in all {
        let world = World::new();
        theirs(
            &world,
            &format!("version:{theirs_names}\nlang:ko_kr\nfov:0.5\n"),
        );
        let one = server(&world, ONE, version);
        let (list, job) = (pack(Vec::new()), job());
        let planned = plan(&one.game, &list, &job.cancel).await.unwrap();
        fit(&one.game, &list, planned, &job).await.unwrap();
        let found = one.value("version");
        assert_eq!(found.as_deref(), named, "{theirs_names} into {version}");
    }
}

#[tokio::test]
async fn a_file_that_lost_a_line_every_game_writes_is_taken_over_by_none() {
    let world = World::new();
    let (one, two) = (server(&world, ONE, "1.21.1"), server(&world, TWO, "1.21.1"));
    let list = pack(vec![look(&world, "a.zip", b"a")]);
    let whole = "version:3955\nfov:0.0\nlang:ko_kr\nkey_key.attack:key.mouse.left\n\
        key_key.jump:key.keyboard.space\nsoundCategory_master:1.0\n";
    // Each time other values, so that each is seen to be taken over.
    for (line, later) in [
        ("lang:", "0.6"),
        ("key_key.attack:", "0.7"),
        ("key_key.jump:", "0.8"),
        ("soundCategory_master:", "0.9"),
    ] {
        one.writes(whole);
        one.start(&pack(Vec::new())).await;
        // Cut at the end of a line, or anything else that lost it.
        let cut: String = whole
            .replace("fov:0.0", "fov:0.5")
            .split_inclusive('\n')
            .filter(|it| !it.starts_with(line))
            .collect();
        one.writes(&cut);
        ended(&world).await;

        // Nothing is written into it, not even the pack of the server.
        one.start(&list).await;

        assert_eq!(one.text(), cut, "{line}");
        two.start(&pack(Vec::new())).await;
        assert_ne!(two.value("fov").as_deref(), Some("0.5"), "{line}");
        // The game writes it whole again, and what the friend changes after that
        // is taken over.
        one.writes(whole);
        ended(&world).await;
        one.start(&pack(Vec::new())).await;
        one.changes("fov", later);
        ended(&world).await;
        two.start(&pack(Vec::new())).await;
        assert_eq!(two.value("fov").unwrap(), later, "{line}");
        ended(&world).await;
    }
}

#[tokio::test]
async fn a_line_that_a_game_leaves_out_does_not_make_its_file_a_cut_one() {
    let world = World::new();
    let (one, two) = (server(&world, ONE, "1.21.1"), server(&world, TWO, "1.21.1"));
    let list = pack(Vec::new());
    one.writes("version:3955\nlang:ko_kr\nfov:0.0\ngraphicsPreset:\"fancy\"\nkey_key.of.a_mod:key.keyboard.m\n");
    one.start(&list).await;
    // A version that does not know the one, and a mod that is gone.
    one.writes("version:3955\nlang:ko_kr\nfov:0.5\n");
    ended(&world).await;

    two.start(&list).await;

    assert_eq!(two.value("fov").unwrap(), "0.5");
}

// Packs that left, and versions that are no releases.

#[tokio::test]
async fn a_pack_the_friend_switched_off_stays_off_when_it_comes_back() {
    let world = World::new();
    let one = server(&world, ONE, "1.21.1");
    one.writes("version:3955\nresourcePacks:[]\n");
    let with = pack(vec![
        look(&world, "off-v1.zip", b"one"),
        look(&world, "on.zip", b"on"),
    ]);
    one.start(&with).await;
    one.changes("resourcePacks", "[\"file/on.zip\"]");
    one.start(&pack(Vec::new())).await;
    assert!(one.packs().is_empty());

    one.start(&pack(vec![
        look(&world, "off-v2.zip", b"two"),
        look(&world, "on.zip", b"on"),
    ]))
    .await;

    assert_eq!(one.packs(), strings(&["file/on.zip"]));
}

#[tokio::test]
async fn packs_of_two_projects_are_never_one_by_their_names() {
    let world = World::new();
    let one = server(&world, ONE, "1.21.1");
    one.writes("version:3955\nresourcePacks:[]\n");
    one.start(&pack(vec![of_project(
        &world,
        "first",
        "Look-1.zip",
        b"one",
    )]))
    .await;
    one.changes("resourcePacks", "[]");

    one.start(&pack(vec![of_project(
        &world,
        "second",
        "Look-2.zip",
        b"two",
    )]))
    .await;

    assert_eq!(one.packs(), strings(&["file/Look-2.zip"]));
}

#[tokio::test]
async fn a_snapshot_counts_as_the_release_it_belongs_to() {
    let world = World::new();
    let from = server(&world, ONE, "1.21.1");
    let list = pack(vec![look(&world, "a.zip", b"a")]);
    from.writes("version:3955\n");
    from.start(&pack(Vec::new())).await;
    from.changes("ao", "false");
    from.changes("renderClouds", "\"fast\"");
    ended(&world).await;
    for (version, ao, clouds) in [
        ("24w14a", true, true),
        ("1.21.5-pre1", true, true),
        ("1.20.2-rc1", true, true),
        ("26.3-snapshot-2", true, true),
        // Of 1.19 before its fourth release.
        ("22w45a", false, true),
        ("21w37a", false, false),
    ] {
        let name = format!("abcd1234-{}", version.replace(['.', '-'], ""));
        let one = server(&world, &name, version);
        one.writes("version:2000\n");

        one.start(&list).await;

        assert_eq!(one.packs(), strings(&["file/a.zip"]), "{version}");
        assert_eq!(one.value("ao").is_some(), ao, "{version}");
        assert_eq!(one.value("renderClouds").is_some(), clouds, "{version}");
    }
}

// A note that cannot be read is not the same as none.

fn note_of(world: &World, name: &str) -> std::path::PathBuf {
    world.dir.path().join(format!("state/options/{name}.json"))
}

#[tokio::test]
async fn while_the_note_of_a_folder_cannot_be_read_nothing_is_written_into_it() {
    let world = World::new();
    let (one, two) = (server(&world, ONE, "1.21.1"), server(&world, TWO, "1.21.1"));
    let list = pack(vec![look(&world, "a.zip", b"a")]);
    one.writes("version:3955\nfov:0.0\nresourcePacks:[]\n");
    one.start(&list).await;
    one.changes("fov", "0.5");
    ended(&world).await;
    one.start(&list).await;
    // The friend changes both, and nothing told that the game has ended.
    one.changes("fov", "0.9");
    one.changes("resourcePacks", "[]");
    let note = note_of(&world, ONE);
    let noted = fs::read(&note).unwrap();
    let held = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&note)
        .unwrap();
    let before = one.text();

    one.ready(&list).await;

    assert_eq!(one.text(), before);
    drop(held);
    assert_eq!(fs::read(&note).unwrap(), noted);
    ended(&world).await;
    two.start(&list).await;
    assert_eq!(two.value("fov").unwrap(), "0.9");
}

#[tokio::test]
async fn a_note_that_is_torn_is_put_aside_and_sharing_goes_on() {
    let world = World::new();
    let one = server(&world, ONE, "1.21.1");
    let list = pack(Vec::new());
    one.writes("version:3955\nfov:0.0\n");
    one.start(&list).await;
    fs::write(note_of(&world, ONE), b"{ torn").unwrap();

    one.start(&list).await;
    one.changes("fov", "0.5");
    ended(&world).await;

    let two = server(&world, TWO, "1.21.1");
    two.start(&list).await;
    assert_eq!(two.value("fov").unwrap(), "0.5");
    let aside = note_of(&world, ONE).with_extension("json.damaged");
    assert_eq!(fs::read(aside).unwrap(), b"{ torn");
}

#[tokio::test]
async fn packs_of_two_projects_are_two_also_under_one_name() {
    let world = World::new();
    let one = server(&world, ONE, "1.21.1");
    one.writes("version:3955\nresourcePacks:[]\n");
    let first = pack(vec![of_project(&world, "first", "Look.zip", b"one")]);
    let second = pack(vec![of_project(&world, "second", "Look.zip", b"two")]);
    one.start(&first).await;
    one.changes("resourcePacks", "[]");

    // The one takes the other's place in the same list.
    one.start(&second).await;
    assert_eq!(one.packs(), strings(&["file/Look.zip"]));
    one.changes("resourcePacks", "[]");

    // And one comes after the other has left.
    one.start(&pack(Vec::new())).await;
    one.start(&first).await;
    assert!(one.packs().is_empty(), "the first was off");
    one.start(&second).await;
    assert!(one.packs().is_empty(), "and so was the second");
}
