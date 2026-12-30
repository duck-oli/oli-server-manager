//! The worlds of a server: which there are, putting one in, using another one and
//! deleting one. In place of Java runs `examples/fake_server.rs`: no real server
//! is ever started. Nothing goes to the Recycle Bin: a folder stands in for it.

mod fake;
// Not all of it is for these tests.
#[allow(dead_code)]
mod restore;

use std::fs::{self, File};
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use flate2::Compression;
use flate2::write::GzEncoder;
use mcsm_core::Error;
use mcsm_core::backup::place::Home;
use mcsm_core::backup::service::Options;
use mcsm_core::backup::{BackupInfo, Cause, MayStop};
use mcsm_core::content::OnBytes;
use mcsm_core::content::worlds::{FoundWorld, World, world_size, worlds, worlds_in};
use mcsm_core::core_change::Why;
use mcsm_core::model::{JavaChoice, LaunchSpec, Server, ServerConfig, ServerKind};
use mcsm_core::run::RunState;
use mcsm_core::store::Listed;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use fake::{Unwritable, config, fake_server, free_port, java_exe};
use restore::{PATIENCE, Place, all_in, differences, noise, write};

type Meanwhile = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

struct Sandbox {
    place: Place,
    /// What every drive has left.
    free: Arc<AtomicU64>,
    /// Where what is trashed goes.
    bin: PathBuf,
    /// Done once, the next time it is asked what a drive has left, as a backup
    /// does while it is made.
    meanwhile: Meanwhile,
    servers: Mutex<Vec<PathBuf>>,
    dir: TempDir,
}

impl Sandbox {
    fn new() -> Sandbox {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        fs::create_dir(&bin).unwrap();
        let free = Arc::new(AtomicU64::new(1 << 40));
        let (told, into) = (free.clone(), bin.clone());
        let meanwhile = Meanwhile::default();
        let then = meanwhile.clone();
        let place = Place::open(dir.path(), |options: &mut Options| {
            options.free_disk = Arc::new(move |_| {
                if let Some(meanwhile) = then.lock().unwrap().take() {
                    meanwhile();
                }
                Some(told.load(Ordering::SeqCst))
            });
            let moved = AtomicU64::new(0);
            options.bin = Some(Arc::new(move |path: &Path| {
                let number = moved.fetch_add(1, Ordering::SeqCst);
                let name = path.file_name().unwrap().to_str().unwrap();
                fs::rename(path, into.join(format!("{number} {name}")))
            }));
        });
        Sandbox {
            place,
            free,
            bin,
            meanwhile,
            servers: Mutex::default(),
            dir,
        }
    }

    /// A server that is off and has no world yet.
    fn add(&self, id: &str, kind: ServerKind) -> PathBuf {
        let dir = self.place.add(&ServerConfig {
            kind,
            ..config(id, "")
        });
        write(&dir, "server.jar", b"the jar");
        write(&dir, "eula.txt", b"eula=false\n");
        write(&dir, "server.properties", b"motd=oak\n");
        dir
    }

    /// A server that can be started: the fake one, which keeps a world and holds
    /// nothing of the game, so nobody agrees to anything here.
    fn add_fake(&self, id: &str) -> PathBuf {
        let exe = java_exe(&self.place.paths);
        if !exe.exists() {
            fs::create_dir_all(exe.parent().unwrap()).unwrap();
            fs::write(exe, fake_server()).unwrap();
        }
        let dir = self.place.add(&config(id, "--world"));
        self.servers.lock().unwrap().push(dir.clone());
        fs::write(dir.join("server.jar"), "").unwrap();
        fs::write(dir.join("eula.txt"), "eula=true\n").unwrap();
        let settings = format!("server-ip=127.0.0.1\nserver-port={}\n", free_port());
        fs::write(dir.join("server.properties"), settings).unwrap();
        dir
    }

    async fn run(&self, id: &str, dir: &Path) {
        self.place.supervisor.start(id, false).await.unwrap();
        let mut state = self.place.supervisor.state(id);
        let running = state.wait_for(|now| matches!(now.state, RunState::Running { .. }));
        tokio::time::timeout(PATIENCE, running)
            .await
            .expect("it does not run")
            .unwrap();
        // The fake one writes its world after it says that it runs.
        let end = std::time::Instant::now() + PATIENCE;
        while !dir.join("world/region.mca").exists() {
            assert!(std::time::Instant::now() < end, "it keeps no world");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn state(&self, id: &str) -> RunState {
        self.place.supervisor.state(id).borrow().state.clone()
    }

    fn server(&self, id: &str) -> Server {
        let found = self.place.ctx.store.servers().into_iter();
        let mut servers = found.filter_map(|listed| match listed {
            Listed::Ok(server) if server.config.id == id => Some(server),
            _ => None,
        });
        servers.next().expect("it is not listed, or broken")
    }

    fn worlds(&self, id: &str) -> Vec<World> {
        worlds(&self.server(id)).unwrap()
    }

    /// The world `name` as it is listed now, as the question about deleting it
    /// keeps it.
    fn shown(&self, id: &str, name: &str) -> World {
        let mut worlds = self.worlds(id).into_iter();
        let shown = worlds.find(|world| world.name.eq_ignore_ascii_case(name));
        shown.unwrap_or_else(|| panic!("{name} is not listed"))
    }

    async fn trash(&self, id: &str, name: &str) -> mcsm_core::Result<()> {
        let shown = self.shown(id, name);
        self.place.backups.trash_world(id, &shown).await
    }

    fn names(&self, id: &str) -> Vec<String> {
        self.worlds(id)
            .into_iter()
            .map(|world| world.name)
            .collect()
    }

    async fn put(&self, id: &str, source: &Path, at: &str) -> mcsm_core::Result<String> {
        let put = self
            .place
            .backups
            .put_world(id, source, at, quiet(), CancellationToken::new())
            .await?;
        assert_eq!(put.as_it_is, None, "{}", put.name);
        Ok(put.name)
    }

    async fn auto_backups(&self, id: &str) -> Vec<BackupInfo> {
        let overview = self.place.backups.overview(id).await.unwrap();
        overview.auto.backups
    }

    /// What an automatic backup holds of a file.
    fn held(&self, id: &str, backup: &str, path: &str) -> Option<Vec<u8>> {
        let dir = self.place.ctx.plans.get(id).unwrap().backup.dir.unwrap();
        let mut contents = Home::open(&dir, id).unwrap().auto_contents(backup).unwrap();
        let at = contents
            .entries()
            .iter()
            .position(|entry| entry.path == path)?;
        let mut bytes = Vec::new();
        contents.copy(at, &mut bytes).unwrap();
        Some(bytes)
    }

    /// A folder beside the servers, for what is put in.
    fn outside(&self) -> PathBuf {
        let dir = self.dir.path().join("outside");
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn zip(&self, name: &str, entries: &[(&str, &[u8])]) -> PathBuf {
        let path = self.outside().join(name);
        fs::write(&path, zipped(entries)).unwrap();
        path
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        // Ends the fake servers that still run.
        for dir in self.servers.lock().unwrap().iter() {
            let _ = fs::write(dir.join("end-of-test"), "");
        }
    }
}

fn quiet() -> OnBytes {
    Arc::new(|_, _| {})
}

/// A `level.dat` of a world that was saved by the version `name`.
fn level_dat(name: &str) -> Vec<u8> {
    fn named(bytes: &mut Vec<u8>, tag: u8, name: &str) {
        bytes.push(tag);
        bytes.extend((name.len() as u16).to_be_bytes());
        bytes.extend(name.as_bytes());
    }
    let mut bytes = Vec::new();
    named(&mut bytes, 10, "");
    named(&mut bytes, 10, "Data");
    named(&mut bytes, 3, "DataVersion");
    bytes.extend(4000i32.to_be_bytes());
    named(&mut bytes, 10, "Version");
    named(&mut bytes, 8, "Name");
    bytes.extend((name.len() as u16).to_be_bytes());
    bytes.extend(name.as_bytes());
    // The ends of `Version`, `Data` and the root.
    bytes.extend([0, 0, 0]);
    let mut packed = GzEncoder::new(Vec::new(), Compression::fast());
    packed.write_all(&bytes).unwrap();
    packed.finish().unwrap()
}

/// A zip of these files, and of folders where a name ends in `/`.
fn zipped(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    // Stored, so that what a test says of a size is all that is wrong with it.
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for (name, bytes) in entries {
        if let Some(folder) = name.strip_suffix('/') {
            zip.add_directory(folder, options).unwrap();
        } else {
            zip.start_file(*name, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
    }
    zip.finish().unwrap().into_inner()
}

/// The zip with the file `name` said to unpack to one byte.
fn understated(mut zip: Vec<u8>, name: &str) -> Vec<u8> {
    // Where the size and the name are in the two headers of an entry.
    let marks: [(&[u8], usize, usize); 2] = [(b"PK\x03\x04", 22, 30), (b"PK\x01\x02", 24, 46)];
    for (mark, size_at, name_at) in marks {
        let found: Vec<usize> = (0..zip.len() - 4)
            .filter(|at| zip[*at..].starts_with(mark))
            .filter(|at| zip[at + name_at..].starts_with(name.as_bytes()))
            .collect();
        assert_eq!(found.len(), 1);
        for at in found {
            zip[at + size_at..at + size_at + 4].copy_from_slice(&1u32.to_le_bytes());
        }
    }
    zip
}

fn junction(link: &Path, to: &Path) {
    // `mklink` takes a `/` for the start of an option.
    let written = |path: &Path| path.to_str().unwrap().replace('/', "\\");
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([written(link), written(to)])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

/// The settings of the server in `dir` with `name` as the world it opens.
fn names_world(dir: &Path, name: &str) {
    let settings = fs::read_to_string(dir.join("server.properties")).unwrap();
    let kept = settings
        .lines()
        .filter(|line| !line.starts_with("level-name"));
    let mut settings: String = kept.map(|line| format!("{line}\n")).collect();
    settings.push_str(&format!("level-name={name}\n"));
    fs::write(dir.join("server.properties"), settings).unwrap();
}

fn settings(dir: &Path) -> String {
    fs::read_to_string(dir.join("server.properties")).unwrap()
}

fn found(at: &str, name: &str, size: usize, version: &str) -> (String, String, u64, String) {
    (at.into(), name.into(), size as u64, version.into())
}

fn said(worlds: Vec<FoundWorld>) -> Vec<(String, String, u64, String)> {
    let said = |world: FoundWorld| {
        let version = world.version.map(|version| version.name);
        (
            world.at,
            world.name,
            world.size,
            version.unwrap_or_default(),
        )
    };
    worlds.into_iter().map(said).collect()
}

#[test]
fn the_nether_and_end_of_paper_are_one_world_with_it() {
    let sandbox = Sandbox::new();
    let dir = sandbox.add("a", ServerKind::Paper);
    write(&dir, "world/level.dat", &level_dat("1.21.4"));
    write(&dir, "world/region/r.0.0.mca", &[1; 100]);
    write(&dir, "world_nether/level.dat", &level_dat("1.21.4"));
    write(&dir, "world_nether/DIM-1/region/r.0.0.mca", &[2; 200]);
    // Without a `level.dat` of its own, and still the End of this world.
    write(&dir, "world_the_end/DIM1/region/r.0.0.mca", &[3; 300]);
    write(&dir, "Another/level.dat", b"not a level file");
    // Of no world, so each is one of its own.
    write(&dir, "lonely_nether/level.dat", &level_dat("1.21.4"));
    write(&dir, "build/level.dat", &level_dat("1.21.4"));
    write(&dir, "build_the_end/notes.txt", b"not the End of anything");
    // None of these is a world, whatever is in it.
    write(&dir, "plugins/level.dat", &level_dat("1.21.4"));
    write(&dir, "Config/level.dat", &level_dat("1.21.4"));
    write(&dir, ".mcsm-import-x/level.dat", &level_dat("1.21.4"));
    write(&dir, "deep/inner/level.dat", &level_dat("1.21.4"));
    let elsewhere = sandbox.outside().join("linked");
    write(&elsewhere, "level.dat", &level_dat("1.21.4"));
    junction(&dir.join("linked"), &elsewhere);

    let found = sandbox.worlds("a");
    let names: Vec<&str> = found.iter().map(|world| world.name.as_str()).collect();
    // The one in use first, the others by name.
    let expected = ["world", "Another", "build", "lonely_nether"];
    assert_eq!(names, expected);
    let world = &found[0];
    assert_eq!(world.folders, ["world", "world_nether", "world_the_end"]);
    assert!(world.in_use);
    assert!(found[1..].iter().all(|world| !world.in_use));
    assert_eq!(world.version.as_ref().unwrap().name, "1.21.4");
    assert_eq!(found[1].version, None);
    assert_eq!(found[2].folders, ["build"]);
    let level = fs::metadata(dir.join("world/level.dat")).unwrap();
    assert_eq!(world.last_played, Some(level.modified().unwrap()));

    let level = level_dat("1.21.4").len() as u64;
    let cancel = CancellationToken::new();
    let size = world_size(&sandbox.server("a"), world, &cancel).unwrap();
    assert_eq!(size, 2 * level + 600);
    cancel.cancel();
    let size = world_size(&sandbox.server("a"), world, &cancel);
    assert!(matches!(size, Err(Error::Cancelled)), "{size:?}");

    // The settings name another one, in other letters.
    names_world(&dir, "another");
    let found = sandbox.worlds("a");
    assert_eq!(found[0].name, "Another");
    assert!(found[0].in_use);
    assert!(!found[1].in_use);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_world_is_found_wherever_it_is_in_a_zip_and_two_are_asked_about() {
    let sandbox = Sandbox::new();
    let level = level_dat("1.21.4");
    let region = noise(1, 3000);
    let entries: [(&str, &[u8]); 7] = [
        ("stuff/deep/My Map/level.dat", &level),
        ("stuff/deep/My Map/session.lock", b"held"),
        ("stuff/deep/My Map/region/r.0.0.mca", &region),
        ("stuff/deep/My Map/data/", b""),
        ("stuff/deep/My Map_nether/DIM-1/region/r.0.0.mca", &region),
        ("stuff/other/level.dat", &level),
        ("stuff/readme.txt", b"not of a world"),
    ];
    let zip = sandbox.zip("maps.zip", &entries);
    let both = 2 * region.len() + level.len();
    let expected = vec![
        found("stuff/deep/My Map", "My Map", both, "1.21.4"),
        found("stuff/other", "other", level.len(), "1.21.4"),
    ];
    assert_eq!(said(worlds_in(&zip).unwrap()), expected);

    // The same from a folder.
    let folder = sandbox.outside().join("unpacked");
    for (name, bytes) in entries.iter().filter(|(name, _)| !name.ends_with('/')) {
        write(&folder, name, bytes);
    }
    assert_eq!(said(worlds_in(&folder).unwrap()), expected);

    // One right at the top is called as what it is in.
    let zip_of_one = sandbox.zip("Skyblock.zip", &[("level.dat", &level)]);
    let expected = vec![found("", "Skyblock", level.len(), "1.21.4")];
    assert_eq!(said(worlds_in(&zip_of_one).unwrap()), expected);
    let top = sandbox.outside().join("unpacked/stuff/other");
    let expected = vec![found("", "other", level.len(), "1.21.4")];
    assert_eq!(said(worlds_in(&top).unwrap()), expected);

    // Only the one that is chosen is put in, without its lock.
    let dir = sandbox.add("a", ServerKind::Paper);
    let told = Arc::new(Mutex::new(Vec::new()));
    let hears = told.clone();
    let on: OnBytes = Arc::new(move |done, total| hears.lock().unwrap().push((done, total)));
    let cancel = CancellationToken::new();
    let put = sandbox
        .place
        .backups
        .put_world("a", &zip, "stuff/deep/My Map", on, cancel)
        .await
        .unwrap();
    assert_eq!((put.name.as_str(), put.as_it_is), ("My Map", None));
    assert_eq!(sandbox.names("a"), ["My Map"]);
    assert_eq!(fs::read(dir.join("My Map/level.dat")).unwrap(), level);
    let put_region = fs::read(dir.join("My Map/region/r.0.0.mca")).unwrap();
    assert_eq!(put_region, region);
    assert!(dir.join("My Map/data").is_dir());
    assert!(!dir.join("My Map/session.lock").exists());
    assert!(dir.join("My Map_nether/DIM-1/region/r.0.0.mca").is_file());
    assert!(!dir.join("other").exists());
    let all = both as u64;
    assert_eq!(told.lock().unwrap().last(), Some(&(all, Some(all))));

    // And from the folder, with the time it had.
    let put = sandbox.put("a", &folder, "stuff/other").await.unwrap();
    assert_eq!(put, "other");
    let before = fs::metadata(folder.join("stuff/other/level.dat")).unwrap();
    let after = fs::metadata(dir.join("other/level.dat")).unwrap();
    assert_eq!(after.modified().unwrap(), before.modified().unwrap());

    // One that is not there any more.
    let gone = sandbox.put("a", &zip, "stuff/gone").await;
    assert!(matches!(gone, Err(Error::Changed { .. })), "{gone:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_zip_that_leads_out_or_swells_leaves_nothing() {
    let sandbox = Sandbox::new();
    let dir = sandbox.add("a", ServerKind::Paper);
    let level = level_dat("1.21.4");
    let with =
        |name: &str, more: (&str, &[u8])| sandbox.zip(name, &[("world/level.dat", &level), more]);
    let leads_out = with("out.zip", ("world/../../evil.txt", b"evil"));
    let device = with("device.zip", ("world/region/CON.mca", b"evil"));
    // No world has a path this long, and many such would fill the memory.
    let long = format!("world/{}x", format!("{}/", "a".repeat(250)).repeat(5));
    let endless = with("long.zip", (&long, b"evil"));
    let twins = sandbox.zip(
        "twins.zip",
        &[
            ("world/level.dat", &level),
            ("world/region/a.mca", b"one"),
            ("world/Region/b.mca", b"two"),
        ],
    );
    let link = sandbox.outside().join("link.zip");
    let mut zip = ZipWriter::new(File::create(&link).unwrap());
    let options = SimpleFileOptions::default();
    zip.start_file("world/level.dat", options).unwrap();
    zip.write_all(&level).unwrap();
    zip.add_symlink("world/region", "../../..", options)
        .unwrap();
    zip.finish().unwrap();
    let swells = sandbox.outside().join("swells.zip");
    let large = noise(2, 100_000);
    let lying = zipped(&[("world/level.dat", &level), ("world/big", &large)]);
    let lying = understated(lying, "world/big");
    fs::write(&swells, lying).unwrap();

    let before = all_in(&dir);
    let everything = all_in(&sandbox.outside());
    for zip in [&leads_out, &device, &twins, &link, &endless] {
        let listed = worlds_in(zip);
        assert!(listed.is_err(), "{zip:?}: {listed:?}");
        let put = sandbox.put("a", zip, "world").await;
        let refused = matches!(
            put,
            Err(Error::BadName(_) | Error::NamesAlike(_) | Error::Link { .. })
        );
        assert!(refused, "{zip:?}: {put:?}");
    }
    // It says that it is small, and is counted while it is unpacked.
    let put = sandbox.put("a", &swells, "world").await;
    assert!(matches!(put, Err(Error::BadArchive(_))), "{put:?}");

    // More than the drive has left.
    let honest = sandbox.zip(
        "big.zip",
        &[("world/level.dat", &level), ("world/big", &large)],
    );
    sandbox.free.store(50_000, Ordering::SeqCst);
    let put = sandbox.put("a", &honest, "world").await;
    assert!(
        matches!(put, Err(Error::DiskFull { need: Some(_) })),
        "{put:?}"
    );

    let not_a_zip = sandbox.outside().join("text.zip");
    fs::write(&not_a_zip, b"not a zip").unwrap();
    let listed = worlds_in(&not_a_zip);
    assert!(matches!(listed, Err(Error::BadArchive(_))), "{listed:?}");

    assert_eq!(differences(&all_in(&dir), &before), Vec::<String>::new());
    let added: Vec<String> = differences(&all_in(&sandbox.outside()), &everything);
    assert_eq!(added, ["big.zip", "text.zip"]);
    assert!(!sandbox.dir.path().join("evil.txt").exists());
    assert!(!dir.parent().unwrap().join("evil.txt").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_that_is_taken_gets_a_number() {
    let sandbox = Sandbox::new();
    let dir = sandbox.add("a", ServerKind::Paper);
    write(&dir, "world/level.dat", b"the one there is");
    // Of no world, and it would be taken for the Nether of one called so.
    write(&dir, "map_nether/level.dat", b"a lonely one");
    let level = level_dat("1.21.4");
    let named = |name: &str| {
        let folder = sandbox.outside().join(name);
        write(&folder, "level.dat", &level);
        folder
    };
    let world = named("World");
    assert_eq!(sandbox.put("a", &world, "").await.unwrap(), "World (2)");
    assert_eq!(sandbox.put("a", &world, "").await.unwrap(), "World (3)");
    let map = named("map");
    assert_eq!(sandbox.put("a", &map, "").await.unwrap(), "map (2)");
    // A folder the server loads programs from is never a world.
    let mods = named("mods");
    assert_eq!(sandbox.put("a", &mods, "").await.unwrap(), "mods (2)");
    // What the app makes itself is not looked at.
    let own = named(".mcsm-mine");
    assert_eq!(sandbox.put("a", &own, "").await.unwrap(), "_.mcsm-mine");
    // What Windows cannot keep as a folder's name is changed.
    let zip = sandbox.zip("trailing..zip", &[("level.dat", &level)]);
    assert_eq!(sandbox.put("a", &zip, "").await.unwrap(), "trailing");
    assert_eq!(
        fs::read(dir.join("world/level.dat")).unwrap(),
        b"the one there is"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_world_of_another_kind_is_put_as_this_kind_reads_it() {
    let sandbox = Sandbox::new();
    let fabric = sandbox.add("f", ServerKind::Fabric);
    let paper = sandbox.add("p", ServerKind::Paper);
    let spigot = sandbox.add("s", ServerKind::Spigot);
    let from_paper = sandbox.outside().join("from-paper");
    write(&from_paper, "world/level.dat", &level_dat("1.21.4"));
    write(&from_paper, "world_nether/level.dat", &level_dat("1.21.4"));
    write(&from_paper, "world_nether/DIM-1/region/r.mca", b"nether");
    write(&from_paper, "world_the_end/level.dat", &level_dat("1.21.4"));
    write(&from_paper, "world_the_end/DIM1/region/r.mca", b"end");

    // Where the Nether and the End are in the world itself, they are put there.
    assert_eq!(
        sandbox.put("f", &from_paper, "world").await.unwrap(),
        "world"
    );
    let nether = fabric.join("world/DIM-1/region/r.mca");
    assert_eq!(fs::read(nether).unwrap(), b"nether");
    let end = fabric.join("world/DIM1/region/r.mca");
    assert_eq!(fs::read(end).unwrap(), b"end");
    // What was given stays as it was.
    assert!(from_paper.join("world_nether/DIM-1/region/r.mca").is_file());

    // Who keeps them beside the world finds them as they were.
    for (id, dir) in [("p", &paper), ("s", &spigot)] {
        assert_eq!(
            sandbox.put(id, &from_paper, "world").await.unwrap(),
            "world"
        );
        let nether = dir.join("world_nether/DIM-1/region/r.mca");
        assert_eq!(fs::read(nether).unwrap(), b"nether");
        assert!(!dir.join("world/DIM-1").exists());
    }

    // Nobody has tried a world of the others with Spigot: it is put as it is.
    let vanilla = sandbox.outside().join("vanilla");
    write(&vanilla, "level.dat", &level_dat("1.21.4"));
    write(&vanilla, "DIM-1/region/r.mca", b"nether");
    let put = sandbox
        .place
        .backups
        .put_world("s", &vanilla, "", quiet(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(put.name, "vanilla");
    assert_eq!(put.as_it_is, Some(Why::NotTried));
    assert!(spigot.join("vanilla/DIM-1/region/r.mca").is_file());

    // Since 26.1 Paper keeps some of the data apart, and Spigot keeps a world
    // in a way no other kind can take.
    let data = "world/dimensions/minecraft/overworld/data/minecraft/weather.dat";
    let newer = sandbox.outside().join("newer");
    write(&newer, "world/level.dat", &level_dat("26.1"));
    write(&newer, data, b"rain");
    assert_eq!(
        sandbox.put("f", &newer, "world").await.unwrap(),
        "world (2)"
    );
    let moved = fabric.join("world (2)/data/minecraft/weather.dat");
    assert_eq!(fs::read(moved).unwrap(), b"rain");
    let spigots = sandbox.outside().join("spigots");
    write(&spigots, "world/level.dat", &level_dat("26.1"));
    write(&spigots, "world_nether/level.dat", &level_dat("26.1"));
    let nether = "world_nether/dimensions/minecraft/the_nether/region/r.mca";
    write(&spigots, nether, b"nether");
    let put = sandbox
        .place
        .backups
        .put_world("f", &spigots, "world", quiet(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(put.as_it_is, Some(Why::SpigotWorld));
    assert_eq!(put.name, "world (3)");
    assert!(fabric.join("world (3)_nether/level.dat").is_file());

    // Nor is it known what a version the list does not have asks for.
    let unknown = sandbox.outside().join("unknown");
    write(&unknown, "w/level.dat", &level_dat("0.0.0-never"));
    write(&unknown, "w_nether/DIM-1/region/r.mca", b"nether");
    let put = sandbox
        .place
        .backups
        .put_world("f", &unknown, "w", quiet(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(put.as_it_is, Some(Why::UnknownVersion));
    assert!(fabric.join("w_nether/DIM-1/region/r.mca").is_file());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_world_is_changed_only_after_a_backup_of_the_one_before() {
    let sandbox = Sandbox::new();
    let dir = sandbox.add("a", ServerKind::Paper);
    write(&dir, "world/level.dat", b"the one before");
    write(&dir, "world_nether/level.dat", b"its nether");
    write(&dir, "world_nether/DIM-1/region/r.mca", b"nether");
    write(&dir, "other/level.dat", b"the other one");

    // No room for the backup: nothing is changed.
    sandbox.free.store(0, Ordering::SeqCst);
    let used = sandbox.place.backups.use_world("a", "other", false).await;
    assert!(matches!(used, Err(Error::NoRoom { .. })), "{used:?}");
    assert_eq!(settings(&dir), "motd=oak\n");
    sandbox.free.store(1 << 40, Ordering::SeqCst);

    sandbox
        .place
        .backups
        .use_world("a", "other", false)
        .await
        .unwrap();
    assert!(settings(&dir).contains("motd=oak\n"));
    assert!(settings(&dir).contains("level-name=other"));
    let backups = sandbox.auto_backups("a").await;
    assert_eq!(backups.len(), 1);
    assert_eq!(backups[0].cause, Cause::BeforeWorld);
    let held = sandbox.held("a", &backups[0].id, "world/level.dat");
    assert_eq!(held.as_deref(), Some(&b"the one before"[..]));
    // The world that was used stays where it is.
    let before = fs::read(dir.join("world/level.dat")).unwrap();
    assert_eq!(before, b"the one before");
    assert_eq!(sandbox.names("a"), ["other", "world"]);

    // The one in use already: there is nothing to do, and nothing to back up.
    sandbox
        .place
        .backups
        .use_world("a", "other", false)
        .await
        .unwrap();
    assert_eq!(sandbox.auto_backups("a").await.len(), 1);

    let gone = sandbox.place.backups.use_world("a", "gone", false).await;
    assert!(matches!(gone, Err(Error::Changed { .. })), "{gone:?}");

    // The world that the settings name is not made yet: nothing to lose.
    names_world(&dir, "not yet");
    sandbox
        .place
        .backups
        .use_world("a", "world", false)
        .await
        .unwrap();
    assert!(settings(&dir).contains("level-name=world\n"));
    assert_eq!(sandbox.auto_backups("a").await.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_is_on_is_stopped_only_if_that_was_said() {
    let sandbox = Sandbox::new();
    let dir = sandbox.add_fake("a");
    write(&dir, "other/level.dat", b"the other one");
    sandbox.run("a", &dir).await;

    let used = sandbox.place.backups.use_world("a", "other", false).await;
    assert!(matches!(used, Err(Error::AlreadyRunning(_))), "{used:?}");
    let state = sandbox.state("a");
    assert!(matches!(state, RunState::Running { .. }), "{state:?}");
    assert!(!settings(&dir).contains("level-name"));
    assert!(sandbox.auto_backups("a").await.is_empty());

    // It was another run that the user was shown.
    let now = sandbox.place.supervisor.state("a").borrow().run.unwrap();
    let leave = MayStop::Run(now + 1);
    let used = sandbox.place.backups.use_world("a", "other", leave).await;
    assert!(matches!(used, Err(Error::RunSince(_))), "{used:?}");
    let state = sandbox.state("a");
    assert!(matches!(state, RunState::Running { .. }), "{state:?}");
    assert!(!settings(&dir).contains("level-name"));

    sandbox
        .place
        .backups
        .use_world("a", "other", MayStop::Run(now))
        .await
        .unwrap();
    // It is not started again.
    assert_eq!(sandbox.state("a"), RunState::Stopped);
    assert!(settings(&dir).contains("level-name=other"));
    let backups = sandbox.auto_backups("a").await;
    let causes: Vec<&Cause> = backups.iter().map(|one| &one.cause).collect();
    assert_eq!(causes, [&Cause::BeforeWorld]);
    // As it was when the server had ended.
    let ended = fs::read(dir.join("world/region.mca")).unwrap();
    let held = sandbox.held("a", &backups[0].id, "world/region.mca");
    assert_eq!(held, Some(ended));
}

/// Without a folder for its backups yet, and with none that could be made.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_is_not_stopped_for_a_backup_folder_that_cannot_be_made() {
    let sandbox = Sandbox::new();
    let dir = sandbox.add_fake("a");
    write(&dir, "other/level.dat", b"the other one");
    sandbox.run("a", &dir).await;
    // Where the backups go unless the user chooses.
    let servers = sandbox.dir.path().join("locked");
    let _locked = Unwritable::new(&servers);
    let store = &sandbox.place.ctx.store;
    let mut app = store.settings();
    app.servers_dir = servers;
    store.save_settings(&app).unwrap();

    let used = sandbox.place.backups.use_world("a", "other", true).await;

    assert!(matches!(used, Err(Error::NoRights(_))), "{used:?}");
    let state = sandbox.state("a");
    assert!(matches!(state, RunState::Running { .. }), "{state:?}");
    assert!(!settings(&dir).contains("level-name"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_world_in_use_cannot_be_deleted() {
    let sandbox = Sandbox::new();
    let dir = sandbox.add_fake("a");
    write(&dir, "new/level.dat", b"named by now");
    write(&dir, "spare/level.dat", b"of nobody");
    write(&dir, "spare_nether/DIM-1/region/r.mca", b"its nether");
    write(&dir, "plugged/level.dat", b"opened by a plugin");
    write(&dir, "plugged/session.lock", b"held");
    let in_use = |deleted: mcsm_core::Result<()>| {
        assert!(matches!(deleted, Err(Error::WorldInUse)), "{deleted:?}");
    };
    let backups = &sandbox.place.backups;

    // Off: the one the settings name.
    write(&dir, "world/level.dat", b"the world");
    in_use(sandbox.trash("a", "world").await);

    // On: the one it was started with, and the one the settings name by now.
    sandbox.run("a", &dir).await;
    names_world(&dir, "New");
    in_use(sandbox.trash("a", "world").await);
    in_use(sandbox.trash("a", "new").await);
    // And one that something else has open.
    let lock = File::options()
        .write(true)
        .open(dir.join("plugged/session.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    in_use(sandbox.trash("a", "plugged").await);
    drop(lock);
    assert_eq!(fs::read_dir(&sandbox.bin).unwrap().count(), 0);

    // Any other goes, with what is beside it, also while the server is on.
    let spare = sandbox.shown("a", "spare");
    backups.trash_world("a", &spare).await.unwrap();
    assert!(!dir.join("spare").exists() && !dir.join("spare_nether").exists());
    assert_eq!(fs::read_dir(&sandbox.bin).unwrap().count(), 2);
    assert!(matches!(sandbox.state("a"), RunState::Running { .. }));
    let gone = backups.trash_world("a", &spare).await;
    assert!(matches!(gone, Err(Error::Changed { .. })), "{gone:?}");

    // One can be put in while it is on, and takes nothing of what it uses.
    let given = sandbox.outside().join("world");
    write(&given, "level.dat", &level_dat("1.21.4"));
    assert_eq!(sandbox.put("a", &given, "").await.unwrap(), "world (2)");
    assert!(matches!(sandbox.state("a"), RunState::Running { .. }));

    // A name that is a link leads to the world in use all the same.
    let other = sandbox.add("b", ServerKind::Paper);
    write(&other, "real/level.dat", b"the world behind the link");
    junction(&other.join("current"), &other.join("real"));
    names_world(&other, "current");
    in_use(sandbox.trash("b", "real").await);
    assert!(other.join("real/level.dat").is_file());
}

/// A server whose launch is in folders that also look like worlds.
fn started_from_worlds(sandbox: &Sandbox, launch: LaunchSpec, jvm_args: &str, java: JavaChoice) {
    let dir = sandbox.place.add(&ServerConfig {
        launch,
        java,
        ..config("a", jvm_args)
    });
    for folder in [
        "jar", "args", "options", "library", "classes", "fabric", "linked", "runtime", "spare",
    ] {
        write(&dir, &format!("{folder}/level.dat"), b"a level");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_holds_what_the_server_is_started_from_is_no_world() {
    let sandbox = Sandbox::new();
    let dir = sandbox.place.dir("a");
    let launch = LaunchSpec::ArgFiles {
        files: vec!["args/win_args.txt".to_string()],
    };
    // The Java the user chose may be one that lies with the server.
    let java = JavaChoice::Custom {
        path: dir.join("runtime/bin/java.exe"),
    };
    started_from_worlds(&sandbox, launch, "@options/more.txt", java);
    write(&dir, "runtime/bin/java.exe", b"a java");
    // What the files of arguments name: a library, a folder of classes, and the
    // jar that is started through a link.
    let args = "-p library/one.jar;library/two.jar\n-cp classes\n-jar linked-to/server.jar\n";
    write(&dir, "args/win_args.txt", args.as_bytes());
    write(&dir, "options/more.txt", b"-Dfile=fabric/server.jar\n");
    write(&dir, "library/one.jar", b"a library");
    write(&dir, "fabric/server.jar", b"the jar");
    write(&dir, "linked/server.jar", b"the jar behind the link");
    junction(&dir.join("linked-to"), &dir.join("linked"));

    assert_eq!(sandbox.names("a"), ["jar", "spare"]);
    assert!(dir.join("args/level.dat").is_file());
}

#[tokio::test(flavor = "multi_thread")]
async fn what_the_jar_of_the_server_takes_with_it_is_no_world() {
    let sandbox = Sandbox::new();
    let dir = sandbox.place.dir("a");
    let launch = LaunchSpec::Jar {
        file: "jar/server.jar".to_string(),
    };
    started_from_worlds(&sandbox, launch, "", JavaChoice::Auto);
    let manifest = b"Manifest-Version: 1.0\nClass-Path: ../library/one.jar\n  ../classes/\n\n";
    write(
        &dir,
        "jar/server.jar",
        &zipped(&[("META-INF/MANIFEST.MF", manifest)]),
    );
    write(&dir, "library/one.jar", b"a library");
    write(&dir, "classes/A.class", b"a class");
    // What Fabric's launcher is told to start.
    write(&dir, "jar/fabric-server-launcher.properties", b"");
    write(
        &dir,
        "fabric-server-launcher.properties",
        b"serverJar=fabric/server.jar\n",
    );
    write(&dir, "fabric/server.jar", b"the game");

    assert_eq!(
        sandbox.names("a"),
        ["args", "linked", "options", "runtime", "spare"]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dimension_folder_that_holds_what_is_started_is_no_part_of_the_world() {
    let sandbox = Sandbox::new();
    let launch = LaunchSpec::Jar {
        file: "spare_nether/server.jar".to_string(),
    };
    let dir = sandbox.place.add(&ServerConfig {
        launch,
        ..config("a", "")
    });
    write(&dir, "server.properties", b"level-name=other\n");
    write(&dir, "spare/level.dat", b"a level");
    write(&dir, "spare_nether/DIM-1/region/r.mca", b"its nether");
    write(&dir, "spare_nether/server.jar", b"the jar");

    assert_eq!(sandbox.shown("a", "spare").folders, ["spare"]);
    sandbox.trash("a", "spare").await.unwrap();
    assert!(dir.join("spare_nether/server.jar").is_file());
}

/// What the server is started from can change after the list was read.
#[tokio::test(flavor = "multi_thread")]
async fn a_world_that_the_server_is_started_from_by_now_is_not_deleted() {
    let sandbox = Sandbox::new();
    let dir = sandbox.place.add(&config("a", "@more.txt"));
    write(&dir, "more.txt", b"-Xss1M\n");
    write(&dir, "server.properties", b"motd=oak\n");
    write(&dir, "spare/level.dat", b"a level");
    write(&dir, "spare_nether/DIM-1/region/r.mca", b"its nether");
    let shown = sandbox.shown("a", "spare");
    // Written there by hand while the question was open.
    write(&dir, "spare_nether/server.jar", b"the jar");
    write(&dir, "more.txt", b"-jar spare_nether/server.jar\n");

    let deleted = sandbox.place.backups.trash_world("a", &shown).await;
    assert!(matches!(deleted, Err(Error::Changed { .. })), "{deleted:?}");
    assert!(dir.join("spare/level.dat").is_file());
    assert!(dir.join("spare_nether/server.jar").is_file());
    assert_eq!(fs::read_dir(&sandbox.bin).unwrap().count(), 0);
}

/// The user agreed to the folders they were asked about, and to no others.
#[tokio::test(flavor = "multi_thread")]
async fn a_world_that_is_another_by_now_is_not_deleted() {
    let sandbox = Sandbox::new();
    let dir = sandbox.add("a", ServerKind::Paper);
    write(&dir, "spare/level.dat", b"a level");
    write(&dir, "spare_nether/DIM-1/region/r.mca", b"its nether");
    let refused = |deleted: mcsm_core::Result<()>| {
        assert!(matches!(deleted, Err(Error::Changed { .. })), "{deleted:?}");
    };
    let backups = &sandbox.place.backups;

    // Another world under the same name.
    let shown = sandbox.shown("a", "spare");
    fs::rename(dir.join("spare"), dir.join("kept")).unwrap();
    write(&dir, "spare/level.dat", b"another level");
    refused(backups.trash_world("a", &shown).await);

    // Another Nether under the same name.
    let shown = sandbox.shown("a", "spare");
    fs::rename(dir.join("spare_nether"), dir.join("kept_nether")).unwrap();
    write(&dir, "spare_nether/DIM-1/region/r.mca", b"another nether");
    refused(backups.trash_world("a", &shown).await);

    // An End that was not there when it was asked.
    let shown = sandbox.shown("a", "spare");
    write(&dir, "spare_the_end/DIM1/region/r.mca", b"an end");
    refused(backups.trash_world("a", &shown).await);

    assert!(dir.join("spare/level.dat").is_file());
    assert_eq!(fs::read_dir(&sandbox.bin).unwrap().count(), 0);
    sandbox.trash("a", "spare").await.unwrap();
    assert_eq!(fs::read_dir(&sandbox.bin).unwrap().count(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn putting_in_that_is_cancelled_leaves_nothing() {
    let sandbox = Sandbox::new();
    let dir = sandbox.add("a", ServerKind::Paper);
    let level = level_dat("1.21.4");
    let large = noise(3, 4 << 20);
    // A world may have a file of any name, also the one that marks a server.
    let entries: [(&str, &[u8]); 3] = [
        ("world/level.dat", &level),
        ("world/a/server.json", b"{}"),
        ("world/big", &large),
    ];
    let zip = sandbox.zip("big.zip", &entries);
    let folder = sandbox.outside().join("folder");
    for (name, bytes) in entries {
        write(&folder, name, bytes);
    }
    let before = all_in(&dir);
    for source in [&zip, &folder] {
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        let all: u64 = entries.iter().map(|(_, bytes)| bytes.len() as u64).sum();
        // In the middle of the large one, when the others are there.
        let on: OnBytes = Arc::new(move |done, _| {
            if done >= 1 << 20 && done < all {
                stop.cancel();
            }
        });
        let put = sandbox
            .place
            .backups
            .put_world("a", source, "world", on, cancel)
            .await;
        assert!(matches!(put, Err(Error::Cancelled)), "{put:?}");
        assert_eq!(differences(&all_in(&dir), &before), Vec::<String>::new());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_world_a_running_server_was_started_with_is_what_is_backed_up() {
    let sandbox = Sandbox::new();
    let dir = sandbox.add_fake("a");
    // No world of its own without the one it is beside.
    write(&dir, "world_nether/DIM-1/region/r.mca", b"its nether");
    write(&dir, "other/level.dat", &level_dat("1.21.4"));
    sandbox.run("a", &dir).await;
    // By now the settings name a world that is not made yet.
    names_world(&dir, "not yet");

    // What cannot be backed up is not changed.
    sandbox.free.store(0, Ordering::SeqCst);
    let used = sandbox.place.backups.use_world("a", "other", true).await;
    assert!(matches!(used, Err(Error::NoRoom { .. })), "{used:?}");
    assert!(settings(&dir).contains("level-name=not yet"));
    sandbox.free.store(1 << 40, Ordering::SeqCst);

    names_world(&dir, "world");
    sandbox.run("a", &dir).await;
    names_world(&dir, "not yet");
    sandbox
        .place
        .backups
        .use_world("a", "other", true)
        .await
        .unwrap();
    assert!(settings(&dir).contains("level-name=other"));
    let backups = sandbox.auto_backups("a").await;
    assert_eq!(backups.len(), 1);
    assert_eq!(backups[0].cause, Cause::BeforeWorld);
    let ended = fs::read(dir.join("world/region.mca")).unwrap();
    let held = sandbox.held("a", &backups[0].id, "world/region.mca");
    assert_eq!(held, Some(ended));
    let held = sandbox.held("a", &backups[0].id, "world_nether/DIM-1/region/r.mca");
    assert_eq!(held.as_deref(), Some(&b"its nether"[..]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_world_whose_lock_cannot_be_looked_at_is_not_deleted() {
    let sandbox = Sandbox::new();
    let dir = sandbox.add("a", ServerKind::Paper);
    write(&dir, "odd/level.dat", &level_dat("1.21.4"));
    // A folder, which cannot be opened as the lock is.
    write(&dir, "odd/session.lock/in-it", b"x");
    let deleted = sandbox.trash("a", "odd").await;
    assert!(
        matches!(deleted, Err(Error::Io { .. } | Error::InUse { .. })),
        "{deleted:?}"
    );
    assert!(dir.join("odd/level.dat").is_file());
    assert_eq!(fs::read_dir(&sandbox.bin).unwrap().count(), 0);
}

#[test]
fn a_zip_of_very_many_worlds_is_looked_through_once() {
    let sandbox = Sandbox::new();
    let level = level_dat("1.21.4");
    let names: Vec<String> = (0..30_000).map(|n| format!("w{n}/level.dat")).collect();
    let entries: Vec<(&str, &[u8])> = names
        .iter()
        .map(|name| (name.as_str(), &level[..]))
        .collect();
    let zip = sandbox.zip("many.zip", &entries);
    let from = std::time::Instant::now();
    assert_eq!(worlds_in(&zip).unwrap().len(), 30_000);
    // Looked through once for each world, it takes many times as long.
    let took = from.elapsed();
    assert!(took < std::time::Duration::from_secs(20), "{took:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_level_dat_that_cannot_be_read_makes_no_world() {
    let sandbox = Sandbox::new();
    let level = level_dat("1.21.4");
    let entries: [(&str, &[u8]); 4] = [
        ("level.dat", b"a marker of something else"),
        ("notes.txt", b"not of a world"),
        ("maps/world/level.dat", &level),
        ("maps/world/session.lock/in-it", b"of nobody"),
    ];
    let zip = sandbox.zip("marked.zip", &entries);
    let folder = sandbox.outside().join("marked");
    for (name, bytes) in entries {
        write(&folder, name, bytes);
    }
    let expected = vec![found("maps/world", "world", level.len(), "1.21.4")];
    assert_eq!(said(worlds_in(&zip).unwrap()), expected);
    assert_eq!(said(worlds_in(&folder).unwrap()), expected);

    // What the game locks is left out, whatever it is.
    let dir = sandbox.add("a", ServerKind::Paper);
    for source in [&zip, &folder] {
        let name = sandbox.put("a", source, "maps/world").await.unwrap();
        assert!(dir.join(&name).join("level.dat").is_file());
        assert!(!dir.join(&name).join("session.lock").exists());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_from_a_folder_is_checked_as_one_from_a_zip() {
    let sandbox = Sandbox::new();
    let dir = sandbox.add("a", ServerKind::Paper);
    let level = level_dat("1.21.4");
    let before = all_in(&dir);
    for (number, bad) in ["CON.mca", "trailing."].into_iter().enumerate() {
        let folder = sandbox.outside().join(format!("bad{number}"));
        write(&folder, "world/level.dat", &level);
        // Windows makes such a name only where it takes it as it is written.
        let real = fs::canonicalize(&folder).unwrap();
        fs::write(real.join("world").join(bad), b"x").unwrap();
        let listed = worlds_in(&folder);
        assert!(matches!(listed, Err(Error::BadName(_))), "{listed:?}");
        let put = sandbox.put("a", &folder, "world").await;
        assert!(matches!(put, Err(Error::BadName(_))), "{put:?}");
    }
    assert_eq!(differences(&all_in(&dir), &before), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_became_a_link_is_not_read_through() {
    let sandbox = Sandbox::new();
    let dir = sandbox.add("a", ServerKind::Paper);
    let folder = sandbox.outside().join("given");
    write(&folder, "world/level.dat", &level_dat("1.21.4"));
    write(&folder, "world/region/r.mca", b"of this world");
    let elsewhere = sandbox.outside().join("elsewhere");
    write(&elsewhere, "r.mca", b"of nothing that was chosen");
    let region = folder.join("world/region");
    let aside = sandbox.outside().join("aside");
    let done = Arc::new(Mutex::new(false));
    // Once the folder was looked through and the copy began.
    let on: OnBytes = Arc::new(move |_, _| {
        let mut done = done.lock().unwrap();
        if !*done {
            fs::rename(&region, &aside).unwrap();
            junction(&region, &elsewhere);
            *done = true;
        }
    });
    let before = all_in(&dir);
    let put = sandbox
        .place
        .backups
        .put_world("a", &folder, "world", on, CancellationToken::new())
        .await;
    assert!(matches!(put, Err(Error::Link { .. })), "{put:?}");
    assert_eq!(differences(&all_in(&dir), &before), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_beside_a_world_is_of_it_only_as_the_games_make_one() {
    let sandbox = Sandbox::new();
    let dir = sandbox.add("a", ServerKind::Vanilla);
    let level = level_dat("1.21.4");
    for world in [
        "old",
        "new",
        "apart",
        "apart_nether",
        "full_nether",
        "full",
        "swapped",
        "x",
        "x_nether_the_end",
    ] {
        write(&dir, &format!("{world}/level.dat"), &level);
    }
    write(&dir, "old_nether/DIM-1/region/r.mca", b"nether");
    write(&dir, "old_the_end/DIM1/region/r.mca", b"end");
    write(
        &dir,
        "new_nether/dimensions/minecraft/the_nether/region/r.mca",
        b"n",
    );
    write(
        &dir,
        "new_the_end/dimensions/minecraft/the_end/region/r.mca",
        b"e",
    );
    // A world someone called so, with an overworld of its own.
    write(&dir, "apart_nether/region/r.mca", b"an overworld");
    write(&dir, "apart_nether/DIM-1/region/r.mca", b"its own nether");
    write(&dir, "full_nether/DIM-1/region/r.mca", b"its own nether");
    write(
        &dir,
        "full_nether/dimensions/minecraft/overworld/region/r.mca",
        b"an overworld",
    );
    // Each only for its own name.
    write(&dir, "swapped_nether/DIM1/region/r.mca", b"an end");
    write(
        &dir,
        "swapped_the_end/dimensions/minecraft/the_nether/r.mca",
        b"n",
    );
    // Three in a row: each folder is of one world.
    write(&dir, "x_nether/level.dat", &level);
    write(&dir, "x_nether/DIM-1/region/r.mca", b"nether");
    write(&dir, "x_nether_the_end/DIM1/region/r.mca", b"end");
    names_world(&dir, "elsewhere");

    let folders: Vec<Vec<String>> = sandbox
        .worlds("a")
        .into_iter()
        .map(|world| world.folders)
        .collect();
    let expected: [&[&str]; 9] = [
        &["apart"],
        &["apart_nether"],
        &["full"],
        &["full_nether"],
        &["new", "new_nether", "new_the_end"],
        &["old", "old_nether", "old_the_end"],
        &["swapped"],
        &["x", "x_nether"],
        &["x_nether_the_end"],
    ];
    assert_eq!(folders, expected);

    // Deleting one takes nothing of the other with it.
    let backups = &sandbox.place.backups;
    sandbox.trash("a", "apart").await.unwrap();
    assert!(dir.join("apart_nether/level.dat").is_file());

    // A folder that only shares the name is a world that can be used.
    names_world(&dir, "full");
    backups.use_world("a", "full_nether", false).await.unwrap();
    assert!(settings(&dir).contains("level-name=full_nether"));

    // The same in a zip.
    let entries: [(&str, &[u8]); 6] = [
        ("w/level.dat", &level),
        ("w_nether/level.dat", &level),
        ("w_nether/region/r.mca", b"an overworld"),
        ("w_nether/DIM-1/region/r.mca", b"its own nether"),
        ("w_the_end/dimensions/minecraft/the_end/r.mca", b"end"),
        ("notes.txt", b"not of a world"),
    ];
    let zip = sandbox.zip("apart.zip", &entries);
    let names: Vec<String> = worlds_in(&zip)
        .unwrap()
        .into_iter()
        .map(|world| world.name)
        .collect();
    assert_eq!(names, ["w", "w_nether"]);
    let put = sandbox.put("a", &zip, "w").await.unwrap();
    assert_eq!(put, "w");
    assert!(dir.join("w/level.dat").is_file());
    assert!(!dir.join("w_nether").exists());
}

/// The zip with every `from` among its names written as `to`, which is as long:
/// for names that the writer of these tests does not make.
fn renamed(path: &Path, from: &[u8], to: &[u8]) {
    assert_eq!(from.len(), to.len());
    let mut bytes = fs::read(path).unwrap();
    let found: Vec<usize> = (0..=bytes.len() - from.len())
        .filter(|at| bytes[*at..].starts_with(from))
        .collect();
    assert!(!found.is_empty());
    for at in found {
        bytes[at..at + to.len()].copy_from_slice(to);
    }
    fs::write(path, bytes).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backslash_in_a_name_of_a_zip_counts_as_a_slash() {
    let sandbox = Sandbox::new();
    let dir = sandbox.add("a", ServerKind::Paper);
    let level = level_dat("1.21.4");
    // As Windows PowerShell writes a zip.
    let zip = sandbox.zip(
        "ps.zip",
        &[
            ("world/level.dat", &level),
            ("world/region/r.mca", b"region"),
            ("world/data/", b""),
        ],
    );
    renamed(&zip, b"world/level.dat", br"world\level.dat");
    renamed(&zip, b"world/region/r.mca", br"world\region\r.mca");
    renamed(&zip, b"world/data/", br"world\data\");
    let expected = vec![found("world", "world", level.len() + 6, "1.21.4")];
    assert_eq!(said(worlds_in(&zip).unwrap()), expected);
    assert_eq!(sandbox.put("a", &zip, "world").await.unwrap(), "world");
    let region = fs::read(dir.join("world/region/r.mca")).unwrap();
    assert_eq!(region, b"region");
    assert!(dir.join("world/data").is_dir());

    // Every check comes after that.
    let leads_out = [
        ("xx/evil.txt", r"..\evil.txt"),
        ("world/aa/bb/evil", r"world\..\..\evil"),
    ];
    for (number, (from, to)) in leads_out.into_iter().enumerate() {
        let name = format!("out{number}.zip");
        let zip = sandbox.zip(&name, &[("world/level.dat", &level), (from, b"evil")]);
        renamed(&zip, from.as_bytes(), to.as_bytes());
        let listed = worlds_in(&zip);
        assert!(matches!(listed, Err(Error::BadName(_))), "{listed:?}");
    }
    let twice = sandbox.zip(
        "twice.zip",
        &[
            ("world/level.dat", &level),
            ("world/a.mca", b"one"),
            ("world_a.mca", b"two"),
        ],
    );
    renamed(&twice, b"world_a.mca", br"world\a.mca");
    let listed = worlds_in(&twice);
    assert!(matches!(listed, Err(Error::NamesAlike(_))), "{listed:?}");
    assert!(!sandbox.dir.path().join("evil").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_logged_of_a_world_that_stays_in_the_bin_names_neither_it_nor_a_folder() {
    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<u8>>>);
    impl Write for Log {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    // What is moved to the bin is moved on a thread of its own.
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();

    let dir = tempfile::tempdir().unwrap();
    let moved = AtomicU64::new(0);
    let place = Place::open(dir.path(), |options: &mut Options| {
        options.free_disk = Arc::new(|_| Some(1 << 40));
        // The first folder goes and cannot come back, the second does not go.
        options.bin = Some(Arc::new(move |path: &Path| {
            match moved.fetch_add(1, Ordering::SeqCst) {
                0 => fs::rename(path, path.with_file_name("gone")),
                _ => Err(std::io::ErrorKind::PermissionDenied.into()),
            }
        }));
    });
    let server = place.add(&config("srv-7", ""));
    write(&server, "secretsauce/level.dat", &level_dat("1.21.4"));
    write(&server, "secretsauce_nether/DIM-1/r.mca", b"nether");
    let listed = place.ctx.store.servers().into_iter();
    let servers = listed.filter_map(|listed| match listed {
        Listed::Ok(server) => Some(server),
        _ => None,
    });
    let server = servers.into_iter().next().unwrap();
    let shown = worlds(&server).unwrap().remove(0);
    let deleted = place.backups.trash_world("srv-7", &shown).await;
    assert!(
        matches!(deleted, Err(Error::LeftInRecycleBin { .. })),
        "{deleted:?}"
    );
    let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(log.contains("srv-7"), "{log}");
    assert!(!log.contains("secretsauce"), "{log}");
}

/// Runs `program`, which is to succeed.
fn command(program: &str, args: &[&str]) {
    let done = Command::new(program).args(args).output().unwrap();
    assert!(done.status.success(), "{program} {args:?}: {done:?}");
}

/// While it lives nobody can look at what is in the folder, or at it.
struct Shut(String);

impl Shut {
    fn new(folder: &Path) -> Shut {
        let folder = folder.to_str().unwrap().replace('/', "\\");
        command("icacls", &[&folder, "/deny", "*S-1-1-0:(OI)(CI)(F)"]);
        Shut(folder)
    }
}

impl Drop for Shut {
    fn drop(&mut self) {
        command("icacls", &[&self.0, "/remove:d", "*S-1-1-0"]);
    }
}

/// The settings of the server in `dir` still name `world`, and nothing was
/// backed up.
async fn assert_unchanged(sandbox: &Sandbox, dir: &Path, world: &str) {
    let named = format!("level-name={world}\n");
    assert!(settings(dir).contains(&named), "{}", settings(dir));
    assert!(sandbox.auto_backups("a").await.is_empty());
}

/// A server that can be started, with another world it could be given.
fn with_another(sandbox: &Sandbox) -> PathBuf {
    let dir = sandbox.add_fake("a");
    write(&dir, "other/level.dat", &level_dat("1.21.4"));
    dir
}

#[tokio::test(flavor = "multi_thread")]
async fn the_world_is_not_changed_when_that_of_the_running_server_is_gone() {
    let sandbox = Sandbox::new();
    let dir = with_another(&sandbox);
    // The fake one writes to `world`, whatever it is told.
    names_world(&dir, "ghost");
    sandbox.run("a", &dir).await;
    let used = sandbox.place.backups.use_world("a", "other", true).await;
    assert!(matches!(used, Err(Error::NoWorld)), "{used:?}");
    assert_unchanged(&sandbox, &dir, "ghost").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_world_is_not_changed_when_the_one_that_ran_cannot_be_looked_at() {
    let sandbox = Sandbox::new();
    let dir = with_another(&sandbox);
    write(&dir, "maps/inner/level.dat", &level_dat("1.21.4"));
    names_world(&dir, "maps/inner");
    sandbox.run("a", &dir).await;
    // By now the settings name one that can be looked at.
    names_world(&dir, "world");
    let shut = Shut::new(&dir.join("maps"));
    let used = sandbox.place.backups.use_world("a", "other", true).await;
    drop(shut);
    assert!(
        matches!(used, Err(Error::Io { .. } | Error::InUse { .. })),
        "{used:?}"
    );
    assert_unchanged(&sandbox, &dir, "world").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_world_is_not_changed_when_the_one_named_can_be_in_no_backup() {
    let sandbox = Sandbox::new();
    let dir = with_another(&sandbox);
    // Off, and what the settings name is there, but never in a backup.
    write(&dir, "plugins/level.dat", &level_dat("1.21.4"));
    names_world(&dir, "plugins");
    let used = sandbox.place.backups.use_world("a", "other", false).await;
    assert!(
        matches!(used, Err(Error::WorldLoadsPrograms(_))),
        "{used:?}"
    );
    assert_unchanged(&sandbox, &dir, "plugins").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_below_a_session_lock_is_no_world() {
    let sandbox = Sandbox::new();
    let level = level_dat("1.21.4");
    let entries: [(&str, &[u8]); 3] = [
        ("session.lock/inside/level.dat", &level),
        ("a/Session.Lock/level.dat", &level),
        ("world/level.dat", &level),
    ];
    let zip = sandbox.zip("locked.zip", &entries);
    let folder = sandbox.outside().join("locked");
    for (name, bytes) in entries {
        write(&folder, name, bytes);
    }
    let dir = sandbox.add("a", ServerKind::Paper);
    let expected = vec![found("world", "world", level.len(), "1.21.4")];
    for source in [&zip, &folder] {
        assert_eq!(said(worlds_in(source).unwrap()), expected);
        let put = sandbox.put("a", source, "session.lock/inside").await;
        assert!(matches!(put, Err(Error::Changed { .. })), "{put:?}");
    }
    assert!(!dir.join("inside").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn two_names_of_a_folder_that_differ_only_in_letters_are_refused() {
    let sandbox = Sandbox::new();
    let dir = sandbox.add("a", ServerKind::Paper);
    let level = level_dat("1.21.4");
    let before = all_in(&dir);
    let twins: [[&str; 2]; 2] = [
        ["world/level.dat", "World/level.dat"],
        ["world/region/a.mca", "world/Region/b.mca"],
    ];
    for (number, names) in twins.into_iter().enumerate() {
        let folder = sandbox.outside().join(format!("twins{number}"));
        fs::create_dir(&folder).unwrap();
        // As a folder of the Linux that Windows runs has it.
        let written = folder.to_str().unwrap().replace('/', "\\");
        command(
            "fsutil",
            &["file", "setCaseSensitiveInfo", &written, "enable"],
        );
        write(&folder, "world/level.dat", &level);
        for name in names {
            write(&folder, name, &level);
        }
        let listed = worlds_in(&folder);
        assert!(matches!(listed, Err(Error::NamesAlike(_))), "{listed:?}");
        let put = sandbox.put("a", &folder, "world").await;
        assert!(matches!(put, Err(Error::NamesAlike(_))), "{put:?}");
    }
    assert_eq!(differences(&all_in(&dir), &before), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_world_that_is_gone_or_another_by_the_end_of_its_backup_is_not_named() {
    for what in ["moved away", "another", "no level.dat"] {
        let sandbox = Sandbox::new();
        let dir = sandbox.add("a", ServerKind::Paper);
        write(&dir, "world/level.dat", b"the one before");
        write(&dir, "other/level.dat", b"the other one");
        let (chosen, aside) = (dir.join("other"), sandbox.outside().join("aside"));
        *sandbox.meanwhile.lock().unwrap() = Some(Box::new(move || match what {
            "no level.dat" => fs::remove_file(chosen.join("level.dat")).unwrap(),
            _ => {
                fs::rename(&chosen, aside).unwrap();
                if what == "another" {
                    write(&chosen, "level.dat", b"another one");
                }
            }
        }));

        let used = sandbox.place.backups.use_world("a", "other", false).await;
        assert!(
            sandbox.meanwhile.lock().unwrap().is_none(),
            "{what}: nothing was done meanwhile"
        );
        assert!(
            matches!(&used, Err(Error::Changed { name }) if name == "other"),
            "{what}: {used:?}"
        );
        assert_eq!(settings(&dir), "motd=oak\n", "{what}");
    }
}
