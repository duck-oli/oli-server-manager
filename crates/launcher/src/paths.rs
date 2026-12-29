//! Where the launcher keeps things: `%LOCALAPPDATA%\oli-launcher`. Every part takes
//! a [`Paths`], so that tests and `--demo` never come near that folder.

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
    /// The folder of the app, with all that follows in it.
    pub root: PathBuf,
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
    /// Those of the signed-in user.
    pub fn detect() -> Result<Paths> {
        let local = std::env::var_os("LOCALAPPDATA").filter(|value| !value.is_empty());
        let local = local.ok_or(mcsm_core::Error::MissingEnv("LOCALAPPDATA"))?;
        Ok(Paths::under(Path::new(&local)))
    }

    /// Those under a folder that stands for `%LOCALAPPDATA%`.
    pub fn under(local: &Path) -> Paths {
        let root = local.join(APP_ID);
        Paths {
            state: root.join("state"),
            games: root.join("games"),
            minecraft: root.join("minecraft"),
            java: root.join("java"),
            cache: root.join("cache"),
            tmp: root.join("tmp"),
            log: root.join("log"),
            root,
        }
    }

    /// Makes the folders that are not there. The app's own is made so that no other
    /// account of the PC gets into it: the secrets of the managers are in it. One
    /// that is there already is held to the same, as `rights::keep_closed` says,
    /// which also refuses a drive that keeps no rights.
    pub fn make(&self) -> Result<()> {
        self.make_with(mcsm_core::rights::keep_closed)
    }

    fn make_with(&self, keep_closed: impl Fn(&Path) -> mcsm_core::Result<()>) -> Result<()> {
        let failed = |path: &Path| {
            let path = path.to_path_buf();
            move |source| mcsm_core::Error::Io { path, source }
        };
        if let Some(above) = self.root.parent() {
            std::fs::create_dir_all(above).map_err(failed(above))?;
        }
        match mcsm_core::rights::make_private(&self.root) {
            // Or as it was made before, or by the user.
            Ok(()) | Err(mcsm_core::Error::Exists { .. }) => {}
            Err(error) => return Err(error.into()),
        }
        // Also a new one: a drive that keeps no rights has not closed it.
        keep(&self.root, &keep_closed)?;
        let folders = [
            &self.state,
            &self.games,
            &self.minecraft,
            &self.java,
            &self.cache,
            &self.tmp,
            &self.log,
        ];
        for folder in folders {
            match std::fs::create_dir(folder) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(failed(folder)(error).into()),
            }
            keep(folder, &keep_closed)?;
        }
        Ok(())
    }

    /// What the parts of the core take, with the folders of the launcher in place of
    /// those of the server manager.
    pub fn core(&self) -> mcsm_core::paths::Paths {
        let mut core = mcsm_core::paths::Paths::with_roots(&self.root, &self.root);
        core.servers = self.games.clone();
        core.java = self.java.clone();
        core.cache = self.cache.clone();
        core.tmp = self.tmp.clone();
        core.buildtools = self.tmp.join("buildtools");
        core.agent = self.tmp.join("agent");
        core.logs = self.log.clone();
        core.state = self.state.clone();
        core.own = vec![self.root.clone()];
        core
    }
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
        assert_eq!(core.state, paths.state);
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
