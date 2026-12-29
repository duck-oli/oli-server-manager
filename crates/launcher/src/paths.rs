//! Where the launcher keeps things. What it knows of the friend is in
//! `%LOCALAPPDATA%\oli-launcher`, and all that is large in the one folder its setup was
//! given, which is the same one unless the friend chose another. Every part takes a
//! [`Paths`], so that tests and `--demo` never come near those folders.

use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
};

use crate::Result;

/// The name of the app's folder, and of what Windows knows it by.
pub const APP_ID: &str = "oli-launcher";
/// The name shown to the user.
pub const APP_NAME: &str = "oli launcher";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// The folder of what the launcher keeps of the friend: `state` and `log`.
    pub root: PathBuf,
    /// The one folder of the setup, with all that is large in it. `root` for a launcher
    /// that was not installed.
    pub place: PathBuf,
    /// The list of the managers, and the key of this PC.
    pub state: PathBuf,
    /// The folders of the games, one for each server.
    pub games: PathBuf,
    /// The files of the game and of its loaders, for all servers, as the official
    /// launcher has them in `.minecraft`.
    pub minecraft: PathBuf,
    pub java: PathBuf,
    /// The files that were fetched, kept by their hash.
    pub cache: PathBuf,
    /// Where a mod loader is made. What is named `loader-*` in it is removed.
    pub tmp: PathBuf,
    pub log: PathBuf,
}

impl Paths {
    /// Those of the signed-in user. The one folder is what the launcher's own entry
    /// of the setup says, which no other account writes.
    pub fn detect() -> Result<Paths> {
        let local = std::env::var_os("LOCALAPPDATA").filter(|value| !value.is_empty());
        let local = local.ok_or(mcsm_core::Error::MissingEnv("LOCALAPPDATA"))?;
        let exe = std::env::current_exe().ok();
        let one = exe.and_then(|exe| mcsm_core::installed::one_folder(&exe));
        Ok(Paths::placed(Path::new(&local), one.as_deref()))
    }

    /// Those under a folder that stands for `%LOCALAPPDATA%`.
    pub fn under(local: &Path) -> Paths {
        Paths::placed(local, None)
    }

    /// [`Paths::under`], with all that is large in the one folder `one`.
    pub fn placed(local: &Path, one: Option<&Path>) -> Paths {
        let root = local.join(APP_ID);
        // As Windows compares names, and without a stroke at the end.
        let names = |path: &Path| path.to_string_lossy().to_lowercase();
        let place: Option<PathBuf> = one.map(|one| one.components().collect());
        let place = place.filter(|one| names(one) != names(&root));
        let place = place.unwrap_or_else(|| root.clone());
        Paths {
            state: root.join("state"),
            log: root.join("log"),
            games: place.join("games"),
            minecraft: place.join("minecraft"),
            java: place.join("java"),
            cache: place.join("cache"),
            tmp: place.join("tmp"),
            root,
            place,
        }
    }

    /// Makes the folders that are not there. The app's own is made so that no other
    /// account of the PC gets into it: the secrets of the managers are in it. One
    /// that is there already is held to the same, as `rights::keep_closed` says,
    /// which also refuses a drive that keeps no rights.
    ///
    /// The one folder, where it is another, holds programs and nothing secret: no
    /// other account changes it, and who may read it, may, see `rights::keep_ours`.
    pub fn make(&self) -> Result<()> {
        self.make_with(mcsm_core::rights::keep_closed)
    }

    /// Makes the one folder alone, as the setup does before the program is put there.
    pub fn make_place(&self) -> Result<()> {
        if self.is_apart() {
            own(&self.place, &mcsm_core::rights::keep_ours)?;
            keep(&self.program(), mcsm_core::rights::keep_ours)
        } else {
            own(&self.root, &mcsm_core::rights::keep_closed)?;
            keep(&self.program(), mcsm_core::rights::keep_closed)
        }
    }

    /// The folder of the program, if the launcher was installed. One that lies ready
    /// there keeps its own rights and its owner, so it is held as the folder it is in:
    /// the exe would run from what another account can change.
    fn program(&self) -> PathBuf {
        self.place.join(crate::place::PROGRAM)
    }

    /// Whether the one folder is another than that of what the launcher keeps.
    fn is_apart(&self) -> bool {
        self.place != self.root
    }

    fn make_with(&self, keep_closed: impl Fn(&Path) -> mcsm_core::Result<()>) -> Result<()> {
        own(&self.root, &keep_closed)?;
        for folder in [&self.state, &self.log] {
            inner(folder, &keep_closed)?;
        }
        let large = [
            &self.games,
            &self.minecraft,
            &self.java,
            &self.cache,
            &self.tmp,
        ];
        if !self.is_apart() {
            keep(&self.program(), &keep_closed)?;
            return large
                .into_iter()
                .try_for_each(|folder| inner(folder, &keep_closed));
        }
        let keep_ours = mcsm_core::rights::keep_ours;
        own(&self.place, &keep_ours)?;
        keep(&self.program(), keep_ours)?;
        // What a game writes there is the friend's own, as what the launcher keeps
        // is: nobody else reads it, whatever the folder above lets them.
        inner(&self.games, &keep_closed)?;
        large[1..]
            .iter()
            .try_for_each(|folder| inner(folder, &keep_ours))
    }

    /// What the parts of the core take, with the folders of the launcher in place of
    /// those of the server manager. Its records are in a folder of their own: the core
    /// reads `servers.json` as the list of the server manager, and the launcher has a
    /// file of that name, which is another.
    pub fn core(&self) -> mcsm_core::paths::Paths {
        let mut core = mcsm_core::paths::Paths::with_roots(&self.root, &self.root);
        core.servers = self.games.clone();
        core.java = self.java.clone();
        core.cache = self.cache.clone();
        core.tmp = self.tmp.clone();
        core.buildtools = self.tmp.join("buildtools");
        core.agent = self.tmp.join("agent");
        core.logs = self.log.clone();
        core.state = self.state.join("core");
        core.own = vec![self.root.clone()];
        if self.is_apart() {
            core.own.push(self.place.clone());
        }
        core
    }
}

fn failed(path: &Path) -> impl FnOnce(std::io::Error) -> mcsm_core::Error + use<> {
    let path = path.to_path_buf();
    move |source| mcsm_core::Error::Io { path, source }
}

/// Makes a folder of the launcher's own with what leads to it, so that no other
/// account gets into a new one, and holds it to what `kept` says.
fn own(folder: &Path, kept: &impl Fn(&Path) -> mcsm_core::Result<()>) -> Result<()> {
    if let Some(above) = folder.parent() {
        std::fs::create_dir_all(above).map_err(failed(above))?;
    }
    match mcsm_core::rights::make_private(folder) {
        // Or as it was made before, or by the user.
        Ok(()) | Err(mcsm_core::Error::Exists { .. }) => {}
        Err(error) => return Err(error.into()),
    }
    // Also a new one: a drive that keeps no rights has not closed it.
    keep(folder, kept)
}

/// Makes a folder in one of the launcher's own, and holds it to the same.
fn inner(folder: &Path, kept: &impl Fn(&Path) -> mcsm_core::Result<()>) -> Result<()> {
    match std::fs::create_dir(folder) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(failed(folder)(error).into()),
    }
    keep(folder, kept)
}

/// Holds a folder to what a new one is.
fn keep(folder: &Path, keep_closed: impl Fn(&Path) -> mcsm_core::Result<()>) -> Result<()> {
    let file = std::fs::symlink_metadata(folder).is_ok_and(|found| found.is_file());
    if file {
        let path = folder.to_path_buf();
        let source = ErrorKind::NotADirectory.into();
        return Err(mcsm_core::Error::Io { path, source }.into());
    }
    Ok(keep_closed(folder)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::one::tests::owner_and_access;

    #[test]
    fn all_of_the_launcher_is_under_its_own_folder() {
        let paths = Paths::under(Path::new(r"X:\local"));
        assert_eq!(paths.root, Path::new(r"X:\local\oli-launcher"));
        for (folder, name) in [
            (&paths.state, "state"),
            (&paths.games, "games"),
            (&paths.minecraft, "minecraft"),
            (&paths.java, "java"),
            (&paths.cache, "cache"),
            (&paths.tmp, "tmp"),
            (&paths.log, "log"),
        ] {
            assert_eq!(folder, &paths.root.join(name));
        }
    }

    /// The paths of the core are by themselves those of the server manager.
    #[test]
    fn no_folder_of_the_core_is_the_server_managers() {
        let paths = Paths::under(Path::new(r"X:\local"));
        let core = paths.core();
        assert_eq!(core.java, paths.java);
        assert_eq!(core.cache, paths.cache);
        assert_eq!(core.tmp, paths.tmp);
        // Not the folder where the launcher's own `servers.json` is, which is none of
        // the core's: it would be read as one, and no Java be got.
        assert_eq!(core.state, paths.state.join("core"));
        assert_eq!(core.logs, paths.log);
        for folder in [&core.java, &core.cache, &core.tmp, &core.state, &core.logs]
            .into_iter()
            .chain([&core.buildtools, &core.agent, &core.servers])
            .chain(&core.own)
        {
            assert!(folder.starts_with(&paths.root), "{folder:?}");
        }
    }

    #[test]
    fn what_is_large_is_in_the_one_folder_and_the_rest_stays() {
        let local = Path::new(r"X:\local");
        let paths = Paths::placed(local, Some(Path::new(r"D:\games\oli")));
        assert_eq!(paths.root, Path::new(r"X:\local\oli-launcher"));
        assert_eq!(paths.place, Path::new(r"D:\games\oli"));
        for (folder, name) in [(&paths.state, "state"), (&paths.log, "log")] {
            assert_eq!(folder, &paths.root.join(name));
        }
        for (folder, name) in [
            (&paths.games, "games"),
            (&paths.minecraft, "minecraft"),
            (&paths.java, "java"),
            (&paths.cache, "cache"),
            (&paths.tmp, "tmp"),
        ] {
            assert_eq!(folder, &paths.place.join(name));
        }
        // The folder of the core is nowhere else, and both are the launcher's own.
        let core = paths.core();
        assert_eq!(core.own, [paths.root.clone(), paths.place.clone()]);
        assert_eq!((&core.java, &core.cache), (&paths.java, &paths.cache));
        assert_eq!(core.state, paths.state.join("core"));
        assert_eq!(core.logs, paths.log);
        // The usual one, however it is written, is the folder of before.
        let usual = Paths::placed(local, Some(Path::new(r"x:\LOCAL\Oli-Launcher\")));
        assert_eq!(usual, Paths::under(local));
    }

    /// Lets the users of the PC read `path`.
    fn readable_by_users(path: &Path) {
        let done = std::process::Command::new("icacls")
            .arg(path)
            .args(["/grant", "*S-1-5-32-545:(OI)(CI)RX", "/Q"])
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
    }

    /// The one folder holds programs and nothing secret: who may read it, may, as in
    /// a folder among the programs, and nobody else changes it.
    #[test]
    fn the_one_folder_is_made_and_nobody_else_changes_it() {
        let temp = tempfile::tempdir().unwrap();
        let one = temp.path().join("one");
        let paths = Paths::placed(&temp.path().join("local"), Some(&one));
        paths.make().unwrap();
        for folder in [&paths.state, &paths.log, &paths.games, &paths.minecraft] {
            assert!(folder.is_dir(), "{folder:?}");
        }
        assert!(paths.java.starts_with(&one) && paths.java.is_dir());
        let (owner, access, user) = owner_and_access(&one);
        assert_eq!(owner, user);
        assert!(access.starts_with("D:P"), "{access}");
        readable_by_users(&one);
        readable_by_users(&paths.root);
        let read = owner_and_access(&one).1;
        paths.make().unwrap();
        assert_eq!(owner_and_access(&one).1, read);
        assert!(!owner_and_access(&paths.root).1.contains(";;;BU)"));
        // What a game writes is the friend's own: nobody else reads it, whatever the
        // folder above lets them.
        readable_by_users(&paths.games);
        readable_by_users(&paths.minecraft);
        paths.make().unwrap();
        assert!(!owner_and_access(&paths.games).1.contains(";;;BU)"));
        assert!(owner_and_access(&paths.minecraft).1.contains(";;;BU)"));
        // The folder the program goes to is held as the one it is in, also one that
        // lay ready there.
        let app = one.join("app");
        std::fs::create_dir(&app).unwrap();
        open_to_all(&app);
        paths.make_place().unwrap();
        assert!(!owner_and_access(&app).1.contains(";;;WD)"));
        open_to_all(&app);
        paths.make().unwrap();
        assert!(!owner_and_access(&app).1.contains(";;;WD)"));
        open_to_all(&one);
        open_to_all(&paths.java);
        paths.make().unwrap();
        for folder in [&one, &paths.java] {
            let (_, access, _) = owner_and_access(folder);
            assert!(!access.contains(";;;WD)"), "{folder:?}: {access}");
        }
    }

    #[test]
    fn the_folders_are_made_and_closed_to_other_accounts() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::under(&temp.path().join("local"));
        paths.make().unwrap();
        for folder in [
            &paths.state,
            &paths.games,
            &paths.minecraft,
            &paths.java,
            &paths.cache,
            &paths.tmp,
            &paths.log,
        ] {
            assert!(folder.is_dir(), "{folder:?}");
        }
        let (owner, access, user) = owner_and_access(&paths.root);
        assert_eq!(owner, user);
        // Nothing from the folder above, and nobody but the user and who could do
        // anything anyway.
        assert!(access.starts_with("D:P"), "{access}");
        assert_eq!(access.matches("(A;").count(), 3, "{access}");
        for who in [&user, "SY", "BA"] {
            assert!(access.contains(&format!(";;;{who})")), "{who}: {access}");
        }
        // Made again, nothing changes and nothing is refused.
        paths.make().unwrap();
    }

    #[test]
    fn what_is_no_folder_is_not_taken_for_one() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::under(temp.path());
        std::fs::write(&paths.root, "a file").unwrap();
        assert!(paths.make().is_err());
        assert_eq!(std::fs::read_to_string(&paths.root).unwrap(), "a file");
    }

    #[test]
    fn a_folder_that_cannot_be_made_is_an_error_that_says_so() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("file"), "").unwrap();
        let error = Paths::under(&temp.path().join("file")).make().unwrap_err();
        assert!(matches!(error, crate::Error::Core(_)), "{error:?}");
    }

    /// Lets everyone into `path`.
    fn open_to_all(path: &Path) {
        let done = std::process::Command::new("icacls")
            .arg(path)
            .args(["/grant", "*S-1-1-0:(OI)(CI)F", "/Q"])
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
    }

    #[test]
    fn folders_of_the_users_that_let_others_in_are_closed_again() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::under(temp.path());
        paths.make().unwrap();
        for folder in [&paths.root, &paths.state, &paths.minecraft] {
            open_to_all(folder);
        }
        paths.make().unwrap();
        for folder in [&paths.root, &paths.state, &paths.minecraft] {
            let (_, access, _) = owner_and_access(folder);
            assert!(!access.contains(";;;WD)"), "{folder:?}: {access}");
        }
    }

    #[test]
    fn a_folder_that_leads_elsewhere_is_not_taken() {
        let temp = tempfile::tempdir().unwrap();
        let elsewhere = temp.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        for name in ["", "state"] {
            let paths = Paths::under(&temp.path().join(format!("local-{name}")));
            let link = paths.root.join(name);
            let link = if name.is_empty() {
                paths.root.clone()
            } else {
                link
            };
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .args([&link, &elsewhere])
                .output()
                .unwrap();
            assert!(made.status.success(), "{made:?}");
            let error = paths.make().unwrap_err();
            assert!(
                matches!(error, crate::Error::Core(mcsm_core::Error::UnsafeFolder(_))),
                "{name}: {error:?}"
            );
            // Nothing was made through it.
            assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
        }
    }

    /// A drive that keeps no rights cannot keep other accounts out, also where the
    /// folder has only just been made on it.
    #[test]
    fn what_cannot_be_closed_is_refused_the_first_time_too() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::under(temp.path());
        let refused = |folder: &Path| Err(mcsm_core::Error::UnsafeFolder(folder.into()));
        let error = paths.make_with(refused).unwrap_err();
        assert!(
            matches!(error, crate::Error::Core(mcsm_core::Error::UnsafeFolder(_))),
            "{error:?}"
        );
        assert!(!paths.state.exists());
    }

    /// It is not mended, and what is to be made in it says so.
    #[test]
    fn a_folder_its_owner_may_only_read_is_an_error_where_something_is_to_be_made() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::under(temp.path());
        std::fs::create_dir(&paths.root).unwrap();
        let icacls = |rights: &[&str]| {
            let done = std::process::Command::new("icacls")
                .arg(&paths.root)
                .args(rights)
                .arg("/Q")
                .output()
                .unwrap();
            assert!(done.status.success(), "{done:?}");
        };
        let me = mcsm_core::rights::user_sid().unwrap();
        icacls(&["/inheritance:r", "/grant:r", &format!("*{me}:(OI)(CI)RX")]);
        let made = paths.make();
        icacls(&["/reset"]);
        assert!(
            matches!(made, Err(crate::Error::Core(mcsm_core::Error::Io { .. }))),
            "{made:?}"
        );
    }
}
