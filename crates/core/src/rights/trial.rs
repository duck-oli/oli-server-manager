//! The rights of new folders tried for real: on the drive that is named, with the
//! backups, the exchange and the Recycle Bin the app has. Nothing is left there.

use std::path::Path;

use tokio_util::sync::CancellationToken;

use crate::backup::service::tests::one_server_with;
use crate::backup::{Cause, Tab, What};
use crate::install::Stage;
use crate::install::private::tests::{access_of, others_only_read, took_over_reading};
use crate::paths::Paths;
use crate::plans::BackupPlan;

/// `MCSM_TRY_IN` names a folder that every account may change, such as an ordinary
/// one on a drive that is not that of Windows.
#[tokio::test]
#[ignore = "uses the Recycle Bin of this PC, for what it takes back out of it"]
async fn a_server_keeps_its_rights_through_all_that_happens_to_it() {
    for alone in [false, true] {
        println!("nobody else signs in on this PC: {alone}");
        try_out(alone).await;
    }
}

async fn try_out(alone: bool) {
    let within = std::env::var_os("MCSM_TRY_IN").expect("MCSM_TRY_IN names a folder");
    let temp = tempfile::tempdir_in(within).unwrap();
    let games = temp.path().join("games");
    std::fs::create_dir(&games).unwrap();
    println!("the folder that was there: {}", access_of(&games));
    let before = access_of(&games);
    // With nobody else on the PC all is as the drive gives it, and somebody with
    // another account can go on with it on another PC.
    let as_the_drive = |path: &Path| access_of(path).contains("ID;0x1301bf;;;AU)");
    let own = |folder: &Path| {
        println!("{}: {}", folder.display(), access_of(folder));
        let good = if alone {
            as_the_drive
        } else {
            others_only_read
        };
        assert!(good(folder), "{}", folder.display());
    };
    let inside = |path: &Path| {
        println!("{}: {}", path.display(), access_of(path));
        let good = if alone {
            as_the_drive
        } else {
            took_over_reading
        };
        assert!(good(path), "{}", path.display());
    };

    let home = temp.path().join("home");
    let mut paths = Paths::with_roots(&home, &temp.path().join("local"));
    paths.alone = alone;
    paths.servers = games.join("servers");
    let backups = one_server_with(paths);
    let store = &backups.ctx.store;
    let server = games.join(r"servers\a");
    own(&server);
    std::fs::write(server.join("server.jar"), "jar").unwrap();
    std::fs::write(server.join("server.properties"), "level-name=world\n").unwrap();
    std::fs::create_dir_all(server.join(r"world\region")).unwrap();
    let level = server.join(r"world\level.dat");
    std::fs::write(&level, "level").unwrap();
    std::fs::write(server.join(r"world\region\r.0.0.mca"), "region").unwrap();
    inside(&level);

    // Backups of both kinds, and one of them put back.
    backups.auto("a", Cause::OnStop).await.unwrap();
    let whole = backups.manual("a", "").await.unwrap();
    let kept = games.join(r"servers\_backups\a");
    own(&kept);
    let zip = std::fs::read_dir(kept.join("manual")).unwrap().next();
    inside(&zip.unwrap().unwrap().path());
    std::fs::write(&level, "played on").unwrap();
    let id = &whole.info.id;
    let restored = backups.restore("a", Tab::Manual, id, What::Whole, false);
    restored.await.unwrap();
    assert_eq!(std::fs::read(&level).unwrap(), b"level");
    own(&server);
    inside(&level);

    // The backups go to another place.
    let moved = games.join("moved");
    let plan = BackupPlan {
        dir: Some(moved.clone()),
        ..backups.ctx.plans.get("a").unwrap().backup
    };
    backups.set_plan("a", plan, true).await.unwrap();
    own(&moved);
    let zip = std::fs::read_dir(moved.join("manual")).unwrap().next();
    inside(&zip.unwrap().unwrap().path());

    // A copy, which is made in a folder of its own and gets its name at the end.
    let stage = Stage::for_copy(&backups.ctx.paths, store, &games.join("servers")).unwrap();
    own(stage.dir());
    std::fs::create_dir(stage.dir().join("world")).unwrap();
    std::fs::copy(&level, stage.dir().join(r"world\level.dat")).unwrap();
    let config = std::fs::read_to_string(server.join("server.json")).unwrap();
    let mut config: serde_json::Value = serde_json::from_str(&config).unwrap();
    config["id"] = "b".into();
    std::fs::write(stage.dir().join("server.json"), config.to_string()).unwrap();
    let cancel = CancellationToken::new();
    let copy = stage.publish(store, "b", &cancel).await.unwrap();
    own(&copy.dir);
    inside(&copy.dir.join(r"world\level.dat"));

    // Another name, as the user gives one in Explorer.
    let named = games.join("named");
    std::fs::rename(&copy.dir, &named).unwrap();
    own(&named);
    std::fs::rename(&named, &copy.dir).unwrap();

    // Into the Recycle Bin and out again, so that nothing stays in it.
    store.trash(&copy.config.id).unwrap();
    assert!(!copy.dir.exists());
    let items = trash::os_limited::list().unwrap();
    let ours = |item: &trash::TrashItem| item.original_path() == copy.dir;
    let ours: Vec<_> = items.into_iter().filter(ours).collect();
    assert_eq!(ours.len(), 1, "look into the Recycle Bin");
    let entries = |access: String| access.split_once('(').unwrap().1.to_string();
    let rights = entries(access_of(&server));
    trash::os_limited::restore_all(ours).unwrap();
    // The same entries. The shell adds a mark for how they were handed down.
    let back = access_of(&copy.dir);
    println!("out of the Recycle Bin: {back}");
    assert_eq!(entries(back), rights);
    inside(&copy.dir.join(r"world\level.dat"));

    assert_eq!(access_of(&games), before);
    drop(backups);
    temp.close().unwrap();
}
