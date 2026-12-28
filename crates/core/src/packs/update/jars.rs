//! The mods and plugins of a server as an update of a modpack sees them:
//! which file is one, on or off, and which two are the same.

use super::*;

/// How a mod or plugin is named that is off.
pub(super) const OFF: &str = ".disabled";

/// The folders a server loads jars from.
pub(super) const JARS: [&str; 2] = ["mods", "plugins"];

/// A mod or plugin: a jar right in one of the folders a server loads them
/// from, on or off.
#[derive(Debug, Clone)]
pub(super) struct Jar {
    /// `mods` or `plugins`.
    pub(super) folder: &'static str,
    /// The name of its file while it is on.
    pub(super) name: String,
    pub(super) on: bool,
    pub(super) sha512: Sha512,
    /// What it calls itself, and which loaders it is for, as far as it says.
    pub(super) id: Option<String>,
    pub(super) loaders: Vec<&'static str>,
    /// The project of Modrinth's it is known as.
    pub(super) project: Option<String>,
}

impl Jar {
    /// Its place while it is on, in small letters: by that it is noted.
    pub(super) fn key(&self) -> String {
        format!("{}/{}", self.folder, self.name).to_lowercase()
    }

    /// Where its file is, or goes.
    pub(super) fn place(&self, on: bool) -> String {
        match on {
            true => format!("{}/{}", self.folder, self.name),
            false => format!("{}/{}{OFF}", self.folder, self.name),
        }
    }

    /// Whether the two are the same mod or plugin: of one name, of one name of
    /// their own, or of one project.
    pub(super) fn is_same(&self, other: &Jar) -> bool {
        let same = |a: &Option<String>, b: &Option<String>| a.is_some() && a == b;
        self.folder == other.folder
            && (self.name.eq_ignore_ascii_case(&other.name)
                || same(&self.id, &other.id)
                || same(&self.project, &other.project))
    }
}

/// The folder and the name of the jar at `at`, if a file there is a mod or a
/// plugin that is on.
pub(super) fn jar_at(at: &str) -> Option<(&'static str, &str)> {
    let (folder, name) = at.split_once('/')?;
    let folder = JARS
        .into_iter()
        .find(|known| folder.eq_ignore_ascii_case(known))?;
    let is_jar = !name.contains('/')
        && name.len() > 4
        && name.is_char_boundary(name.len() - 4)
        && name[name.len() - 4..].eq_ignore_ascii_case(".jar");
    is_jar.then_some((folder, name))
}

/// The folder, the name while it is on and whether it is on, of the jar at
/// `at`, if a file there is a mod or a plugin.
pub(super) fn jar_slot(at: &str) -> Option<(&'static str, &str, bool)> {
    let from = at.len().checked_sub(OFF.len());
    let on = from.and_then(|from| at.get(from..).filter(|end| end.eq_ignore_ascii_case(OFF)));
    match (on, from) {
        (Some(_), Some(from)) => jar_at(&at[..from]).map(|(folder, name)| (folder, name, false)),
        _ => jar_at(at).map(|(folder, name)| (folder, name, true)),
    }
}

/// The mods and plugins in the folder of the server, with what is known
/// of each.
pub(super) fn jars_in(root: &Path, record: &Record, job: &Job) -> Result<Vec<Jar>> {
    let mut jars = Vec::new();
    for folder in JARS {
        let found = spot(root, folder)?;
        let dir = path_of(root, &found.at);
        let is_folder = found.is_there
            && std::fs::symlink_metadata(&dir)
                .is_ok_and(|found| found.is_dir() && !is_link(&found));
        if !is_folder {
            continue;
        }
        let unread = |error| failed(&dir, error);
        for entry in std::fs::read_dir(&dir).map_err(unread)? {
            let entry = entry.map_err(unread)?;
            let Ok(file) = entry.file_name().into_string() else {
                continue;
            };
            let on = !file.to_lowercase().ends_with(OFF);
            let name = match on {
                true => file.as_str(),
                false => &file[..file.len() - OFF.len()],
            };
            let at = format!("{folder}/{name}");
            let plain = std::fs::symlink_metadata(entry.path())
                .is_ok_and(|found| found.is_file() && !is_link(&found));
            if jar_at(&at).is_none() || !plain {
                continue;
            }
            job.check()?;
            let sha512 = sha512_of(&entry.path()).map_err(|error| failed(&entry.path(), error))?;
            let said = facts_of(&entry.path()).unwrap_or_default();
            jars.push(Jar {
                folder,
                name: name.to_string(),
                on,
                sha512,
                id: said.id,
                loaders: said.loaders,
                project: record.project_of(&at, &sha512).map(String::from),
            });
        }
    }
    Ok(jars)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_jar_is_one_right_in_the_folders_a_server_loads_from() {
        assert_eq!(jar_at("mods/a.jar"), Some(("mods", "a.jar")));
        assert_eq!(jar_at("Plugins/B.JAR"), Some(("plugins", "B.JAR")));
        for none in [
            "mods/a.jar.disabled",
            "mods/sub/a.jar",
            "config/a.jar",
            "a.jar",
            "mods/.jar",
            "mods/a.zip",
        ] {
            assert_eq!(jar_at(none), None, "{none}");
        }
    }

    #[test]
    fn a_jar_that_is_off_is_told_with_its_name_while_it_is_on() {
        assert_eq!(jar_slot("mods/a.jar"), Some(("mods", "a.jar", true)));
        let off = Some(("mods", "a.jar", false));
        assert_eq!(jar_slot("Mods/a.jar.DISABLED"), off);
        assert_eq!(jar_slot("mods/a.toml.disabled"), None);
        assert_eq!(jar_slot("mods/.disabled"), None);
        assert_eq!(jar_slot("config/a.jar.disabled"), None);
    }
}
