//! What can go wrong. The wording shown to the user lives in the manager.

use std::path::PathBuf;

use crate::backup::place::BadPlace;
use crate::config::ParseError;
use crate::files::LockReason;
use crate::places::{Kind, Refused};
use crate::plans::BadSchedule;
use crate::reach::NotAllowed;
use crate::rights::{Never, Use};

/// What helps where the worlds of a backup do not go back alone, see
/// [`Error::WorldOfOtherKind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Instead {
    /// All of the server goes back from it.
    Whole,
    /// It holds only worlds, and the change of the core since can be taken
    /// back first.
    UndoFirst,
    /// It holds only worlds: they can be exported.
    Export,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Windows did not say where a user folder is.
    #[error("environment variable {0} is not set")]
    MissingEnv(&'static str),
    /// Reading or writing a file or folder failed.
    #[error("cannot access {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// A JSON file of ours cannot be read or produced.
    #[error("cannot process JSON in {path}: {source}")]
    Json {
        path: PathBuf,
        source: serde_json::Error,
    },
    /// Something else kept writing to the file, so it was not overwritten.
    #[error("{0} changed while it was being saved")]
    ChangedOnDisk(PathBuf),
    /// A settings file, or the text meant to go into one, cannot be understood.
    #[error("cannot read the settings in {file}: {source}")]
    Parse { file: String, source: ParseError },
    /// A value that cannot be put into a settings file.
    #[error("cannot change {key}: {reason}")]
    BadValue { key: String, reason: &'static str },
    /// No listed server has this id.
    #[error("no server with id {0}")]
    UnknownServer(String),
    /// The folder of a listed server holds another one by now: its `server.json` has
    /// another id. Nothing is done there for the listed one.
    #[error("another server is in {0}")]
    OtherServer(PathBuf),
    /// A server with this id or folder is in the list already.
    #[error("already in the server list: {0}")]
    AlreadyListed(String),
    /// The folder lies inside a listed server's folder, or holds one.
    #[error("{dir} and the listed server folder {listed} are inside one another")]
    Nested { dir: PathBuf, listed: PathBuf },
    /// The folder already has a `server.json` this call did not write.
    #[error("{0} already has a server.json")]
    ConfigExists(PathBuf),
    /// The server is being moved to the Recycle Bin.
    #[error("server {0} is being moved to the Recycle Bin")]
    Busy(String),
    /// Files in its folder are being replaced, which is short.
    #[error("files of server {0} are being changed")]
    Changing(String),
    /// The server was started or stopped since the user was asked.
    #[error("server {0} was started or stopped meanwhile")]
    RunSince(String),
    /// The server runs, or is about to, so it can be neither started nor removed.
    #[error("server {0} is running")]
    AlreadyRunning(String),
    /// Another program than this app runs the server.
    #[error("server {0} is run by another program")]
    RunsElsewhere(String),
    /// There is no process of the server to talk to or to end.
    #[error("server {0} is not running")]
    NotRunning(String),
    /// So many commands wait for the server already that it takes no more.
    #[error("server {0} does not keep up with its commands")]
    CommandsWaiting(String),
    /// The server runs but has closed its input.
    #[error("server {0} reads no commands any more")]
    ConsoleClosed(String),
    /// The folder could not be moved to the Recycle Bin.
    #[error("cannot move {path} to the Recycle Bin: {reason}")]
    Trash { path: PathBuf, reason: String },
    /// The server on the other side could not be reached, or the answer broke off.
    #[error("cannot reach the server")]
    Offline,
    /// The server answered with a status that is not a success.
    #[error("the server answered with status {0}")]
    HttpStatus(u16),
    /// The service takes no more questions just now.
    #[error("too many requests")]
    TooManyRequests,
    /// The request could not be made at all, such as for a malformed URL.
    #[error("cannot make the request: {0}")]
    Request(String),
    /// A downloaded file is not the one that was promised.
    #[error("{file} does not match its checksum or size")]
    HashMismatch { file: String },
    /// The disk has no room left.
    #[error("the disk is full")]
    DiskFull {
        /// Size of the file that did not fit, when known.
        need: Option<u64>,
    },
    /// The user stopped the operation.
    #[error("cancelled")]
    Cancelled,
    /// A schedule goes on, or a server that crashed is about to be started.
    #[error("a schedule goes on")]
    ScheduleGoesOn,
    /// None begins while a folder of the app is moved.
    #[error("the schedules are held")]
    SchedulesHeld,
    /// The publisher has no such game version.
    #[error("no such game version: {0}")]
    UnknownVersion(String),
    /// The game version has no such build that can be installed.
    #[error("no build {build} for game version {game}")]
    UnknownBuild { game: String, build: String },
    /// The game version is known but has nothing that can be installed.
    #[error("nothing can be installed for game version {0}")]
    NoBuild(String),
    /// An answer from outside lacks what it should hold, or holds something else.
    #[error("cannot understand the answer from {url}: {reason}")]
    BadAnswer { url: String, reason: String },
    /// A list made to come with the app is not fit to.
    #[error("the list of {kind} cannot come with the app: {reason}")]
    BadBundle { kind: &'static str, reason: String },
    /// Arclight was asked for without saying which mod loader.
    #[error("Arclight needs a mod loader")]
    MissingLoader,
    /// Neither Mojang nor Adoptium has this Java.
    #[error("no Java {major} can be downloaded")]
    NoJava { major: u32 },
    /// A Java of the user's own that the server cannot run with.
    #[error("Java {has} is too old: Java {needs} is needed")]
    JavaTooOld { has: u32, needs: u32 },
    /// The program did not answer `-version` the way Java does.
    #[error("{0} is not a Java that can be used")]
    NotJava(PathBuf),
    /// Not a path inside a server's folder, or a name Windows would not keep.
    #[error("not a usable name: {0:?}")]
    BadName(String),
    /// A file or folder of a server whose name no backup can keep: Windows would
    /// not make it again as it is.
    #[error("no backup can keep the name of {0:?}")]
    NameUnkept(String),
    /// One of two names of a server that the disk keeps apart and the app takes
    /// for one, so that a backup could not put both back.
    #[error("{0:?} and another name are one to the app")]
    NamesAlike(String),
    /// A folder a server loads programs from, named as the world it opens: putting
    /// back worlds would bring programs with them.
    #[error("{0:?} holds programs of the server and is no world")]
    WorldLoadsPrograms(String),
    /// The server folder itself can be neither renamed nor trashed.
    #[error("the server folder itself cannot be changed")]
    RootFolder,
    /// A link is never followed.
    #[error("{name} is a link")]
    Link { name: String },
    /// Something is in the way.
    #[error("there is already something named {name}")]
    Exists { name: String },
    /// Something of the user's own is where the new modpack has a file or a
    /// folder, at this place of the server folder: the pack is not updated.
    #[error("{name} is in the way of the modpack")]
    PackBlocked { name: String },
    /// A part of the server folder that must not be changed now.
    #[error("{name} cannot be changed now")]
    Locked { name: String, reason: LockReason },
    /// A world, which is only trashed once the user has said so.
    #[error("trashing {name} needs a confirmation")]
    Unconfirmed { name: String },
    /// The Recycle Bin cannot take it, and nothing is deleted for good.
    #[error("the Recycle Bin cannot take {name}")]
    NoRecycleBin { name: String },

    /// A change of contents that is not the last one of its server any more,
    /// or of which what went is not kept any more.
    #[error("that change cannot be taken back any more")]
    NoSuchChange,
    /// The server folder is no longer the one that was opened.
    #[error("{0} is not the folder that was opened")]
    RootChanged(PathBuf),
    /// Something else is at a place than what was checked or made there.
    #[error("{name} was replaced by something else meanwhile")]
    Changed { name: String },
    /// An `Undo` for what was trashed from another folder.
    #[error("these were trashed from another folder")]
    OtherFolder,
    /// A failed import could not take back all it had put there. `names` now
    /// hold something else, which was left; `in_bin` are old contents that stay
    /// in the Recycle Bin.
    #[error("could not take back {}", names.join(", "))]
    NotTakenBack {
        names: Vec<String>,
        in_bin: Vec<String>,
        source: Box<Error>,
    },
    /// Deleting for good is only for what the Recycle Bin refused.
    #[error("{name} was not refused by the Recycle Bin")]
    BinWouldTake { name: String },
    /// Deleting for good stopped; these paths in the server folder are still
    /// there, at least in part.
    #[error("could not delete {}", names.join(", "))]
    NotDeleted {
        names: Vec<String>,
        source: Box<Error>,
    },
    /// A failed call could not bring back what it had moved.
    #[error("still in the Recycle Bin: {}", names.join(", "))]
    LeftInRecycleBin { names: Vec<String> },
    /// Another program has it open.
    #[error("{name} is in use by another program")]
    InUse { name: String },
    /// Not a text file that can be edited, or a text that would not make one.
    #[error("{name} is not a text file that can be edited")]
    NotText { name: String },
    /// The text holds characters CP949 has not; UTF-8 would hold them.
    #[error("{name} cannot be saved as CP949")]
    NeedsUtf8 { name: String },
    /// A folder cannot be copied into itself.
    #[error("{name} cannot be copied into itself")]
    IntoItself { name: String },
    /// A server cannot be made without the user's own yes to the EULA.
    #[error("the Minecraft EULA was not accepted")]
    EulaNotAccepted,
    /// Nothing can be made in the folder chosen for new servers.
    #[error("cannot write to the folder {0}")]
    FolderNotWritable(PathBuf),
    /// A server in this folder would have a path Windows cannot start programs in.
    #[error("the path of the folder {0} is too long")]
    PathTooLong(PathBuf),
    /// A folder shared by all accounts of the PC cannot be trusted: another
    /// account owns it or may change it, or it is a link.
    #[error("other accounts of this PC may be able to change {0}")]
    UnsafeFolder(PathBuf),
    /// The program that sets up a server ended with an error.
    #[error("the installer failed with code {code}")]
    InstallerFailed {
        code: i32,
        /// The last lines it printed, for the screen only: they can hold the
        /// user's name.
        tail: Vec<String>,
    },
    /// What ran to set a server up could not be shown to be over, so nothing is
    /// made of its folder, which is removed at the next start.
    #[error("a program that sets the server up may still be running")]
    StillRunning,
    /// An installer ended well but left no server that can be started, or what
    /// a folder that is added is to be started with is not there.
    #[error("there is nothing to start")]
    NothingToStart,
    /// A folder that is to be added holds neither a jar nor a
    /// `server.properties`.
    #[error("{0} holds no server")]
    NotAServer(PathBuf),
    /// Neither a mod, a plugin nor a data pack: not a jar or zip that can be
    /// read, or a folder that is no data pack.
    #[error("this is no mod, plugin or data pack")]
    NotContent,
    /// An address that is not downloaded from: not https, or one into this
    /// computer or the home network. It is not told, as it is someone else's text.
    #[error("nothing is downloaded from this address")]
    BadAddress,
    /// A drive, a folder of the user, of Windows or of the app, or one that
    /// holds such a one: trashing the server would take all of it.
    #[error("{0} cannot be a server folder")]
    UnsuitableFolder(PathBuf),
    /// A folder that backups are kept in, one in such a folder, or one that
    /// `holds` such a folder: the backups there could not be used any more, or
    /// would go to the Recycle Bin with the server.
    #[error("{dir} cannot be a server folder for the backups there")]
    BackupFolder { dir: PathBuf, holds: bool },
    /// A folder the app keeps for itself and empties without asking, or one in
    /// it: no server is made, added or listed there.
    #[error("{0} belongs to the app")]
    OwnFolder(PathBuf),
    /// Something of the app's that was to be removed has a server in it by now, so
    /// it stays.
    #[error("there is a server in {0}, which was to be removed")]
    HoldsServer(PathBuf),
    /// Something of the app's that was to be removed or moved has the backups of
    /// a server in it by now, so it stays.
    #[error("there are backups in {0}, which was to be removed")]
    HoldsBackups(PathBuf),
    /// The folder of the app's that is not there, such as while its drive is away.
    #[error("the folder for {0:?} is not there")]
    PlaceAway(Kind),
    /// What says where the user has the app keep things cannot be understood, and it
    /// is not guessed.
    #[error("cannot tell where the app keeps things")]
    PlacesDamaged,
    /// A place the user chose cannot be taken.
    #[error("the place cannot be used: {0:?}")]
    BadPlace(Refused),
    /// What is offered as a new version of the app was not signed by who makes it.
    #[error("the new version is not signed by who makes the app")]
    NotSigned,
    /// A schedule that cannot be saved as it is.
    #[error("the schedule cannot be saved: {0:?}")]
    BadSchedule(BadSchedule),
    /// A folder that cannot take the backups of a server.
    #[error("the backup folder cannot be used: {0:?}")]
    BackupPlace(BadPlace),
    /// The server has no world, or an empty one, so there is nothing to back up.
    #[error("there is no world to back up")]
    NoWorld,
    /// A world that is a link, or is reached through one, which is not followed.
    #[error("the world {0} is a link")]
    WorldIsLink(String),
    /// A file of a world was written to each time it was read.
    #[error("{0} kept changing while it was backed up")]
    WorldChanging(String),
    /// What a backup holds of this file, or its list, is not what was stored.
    #[error("{0} is damaged in the backup")]
    BackupDamaged(String),
    /// The backup is there, but Windows did not say that it is on the disk, so it may
    /// not outlast a power cut.
    #[error("the backup may not be on the disk yet: {0}")]
    BackupUnsettled(std::io::Error),
    /// The user wants to keep it.
    #[error("the backup is to be kept")]
    BackupKept,
    /// The folder has no such backup.
    #[error("no backup {0}")]
    UnknownBackup(String),
    /// The drive of the backups has less room than one may take.
    #[error("a backup may take {need} bytes, and {free} are free")]
    NoRoom { need: u64, free: u64 },
    /// The server runs where nothing can be typed to it, so it cannot be kept from
    /// writing to its world.
    #[error("server {0} cannot be kept from saving")]
    CannotPauseSaving(String),
    /// The server did not come to say in time that its world is on the disk.
    #[error("server {0} did not say that it has saved")]
    NotSaved(String),
    /// The server was told not to save, and may not have heard that it is to again.
    #[error("server {0} may not be saving its world")]
    SavingMayBeOff(String),
    /// The backup holds no world with a `level.dat`, so none is put back from it.
    #[error("the backup holds no world")]
    NoWorldInBackup,
    /// The worlds of the backup are as another kind of server keeps them, and
    /// cannot be moved to where the kind the server has now looks for them.
    /// Only all of the server goes back from it, with the kind it had.
    #[error("the worlds of the backup are of another kind of server")]
    WorldOfOtherKind(Instead),
    /// Something was being exchanged in the folder of the server when that broke
    /// off, a backup that was put back or another core, and what was there could
    /// not be put back yet. The server is not started as it is.
    #[error("server {0} is between how it was and what was to come")]
    RestoreUnfinished(String),
    /// The core of the server is not changed to the kind that was asked for:
    /// its world could not be taken along, or nobody has tried it.
    #[error("the core is not changed: {0:?}")]
    CoreChangeRefused(crate::core_change::Why),
    /// What the app wrote down of the last change of the core of this server,
    /// or of taking one back, cannot be read or brought to its end just now.
    /// Until it can, which is tried at each start of the app and before each
    /// job of the server, its core is not changed and no change is taken back.
    #[error("what is noted of the core of server {0} is not settled")]
    CoreUnsettled(String),
    /// What is kept of a core is not what was stored, or is not there. Whoever
    /// wanted it downloads it anew, so this is not shown.
    #[error("the kept core is damaged")]
    CoreDamaged,
    /// A `level.dat` that cannot be read as one.
    #[error("{0} cannot be read as the file of a world")]
    BadLevelFile(PathBuf),
    /// A list of players that cannot be read, which nothing is written to.
    #[error("the list {file} cannot be read")]
    ListUnreadable { file: &'static str },
    /// A world the settings have the server open, or that is open now, so it is
    /// not deleted.
    #[error("the world is in use")]
    WorldInUse,
    /// A file that was to be unpacked is not a zip, is damaged or locked with a
    /// password, or holds more than is taken.
    #[error("{0} cannot be unpacked")]
    BadArchive(String),
    /// A modpack that is damaged, or that holds or asks for what must not come
    /// into a server. All of it is refused.
    #[error("the modpack cannot be used")]
    BadPack,
    /// A modpack of CurseForge that names its mods by numbers instead of holding
    /// them: no server can be made of it.
    #[error("the modpack holds no mods")]
    PackWithoutMods,
    /// A server pack that does not say what server it is for, made without the
    /// user having said it.
    #[error("the modpack does not say what server it is for")]
    PackKindUnknown,
    /// The publisher has no more the very build a modpack is made for. No other
    /// is taken in its place.
    #[error("the build the modpack is made for is gone")]
    BuildGone,
    /// The file of the modpack is of another project than was chosen, or for
    /// another mod loader than was chosen or the server has, and the user did
    /// not agree to just that. Nothing is downloaded, stopped or changed.
    #[error("the modpack is of another project or mod loader than was chosen")]
    PackOfAnother,
    /// Something waits to be done with the mods, plugins or data packs of the
    /// server at its next start. Its modpack is not updated over that: what
    /// waits is given up first, which is the user's to say.
    #[error("a change of the contents of server {0} waits")]
    ContentWaits(String),
    /// The modpack of the server was updated, or an update was taken back,
    /// and the folder is whole, but what the app notes of it could not be
    /// written yet. Nothing else is changed in the server before it is.
    #[error("what is noted of the modpack of {0} is not settled")]
    PackUnsettled(String),
    /// The firewall of Windows was not told to let friends in.
    #[error("the firewall was not changed: {0:?}")]
    Firewall(NotAllowed),
    /// Only an administrator may write in the folder, and can give it to the
    /// user: see [`crate::rights::allow`]. Nothing was begun.
    #[error("a folder needs rights")]
    NeedsRights { folder: PathBuf, what: Use },
    /// The folder is one that is never given to a user.
    #[error("a folder is never given: {0:?}")]
    NoRights(Never),
    /// The folder cannot be written to although an administrator agreed, as when
    /// a virus scanner guards it.
    #[error("the rights of a folder were not changed")]
    RightsNotTaken,
    /// As [`Error::RightsNotTaken`], and what was begun could not be taken back:
    /// a new folder is left, or an entry in the list of one that was there.
    #[error("the rights of a folder were not put back")]
    RightsNotPutBack,
    /// The user said no when Windows asked about a folder.
    #[error("rights for a folder were not allowed")]
    RightsDeclined,
}

impl Error {
    /// What a log gets of it: never its text, which can hold a path or what a
    /// publisher answered.
    pub fn kind(&self) -> &'static str {
        match self {
            Error::MissingEnv(_) => "missing environment variable",
            Error::Io { .. } => "io",
            Error::Json { .. } => "json",
            Error::ChangedOnDisk(_) => "changed on disk",
            Error::Parse { .. } => "parse",
            Error::BadValue { .. } => "bad value",
            Error::OtherServer(_) => "other server",
            Error::UnknownServer(_) => "unknown server",
            Error::AlreadyListed(_) => "already listed",
            Error::Nested { .. } => "nested folders",
            Error::ConfigExists(_) => "config exists",
            Error::Busy(_) => "busy",
            Error::Changing(_) => "changing",
            Error::RunSince(_) => "run since",
            Error::AlreadyRunning(_) => "already running",
            Error::RunsElsewhere(_) => "runs elsewhere",
            Error::NotRunning(_) => "not running",
            Error::CommandsWaiting(_) => "commands waiting",
            Error::ConsoleClosed(_) => "console closed",
            Error::Trash { .. } => "recycle bin",
            Error::Offline => "offline",
            Error::HttpStatus(_) => "http status",
            Error::TooManyRequests => "too many requests",
            Error::Request(_) => "request",
            Error::HashMismatch { .. } => "hash mismatch",
            Error::DiskFull { .. } => "disk full",
            Error::Cancelled => "cancelled",
            Error::ScheduleGoesOn => "schedule_goes_on",
            Error::SchedulesHeld => "schedules_held",
            Error::UnknownVersion(_) => "unknown version",
            Error::UnknownBuild { .. } => "unknown build",
            Error::NoBuild(_) => "no build",
            Error::BadAnswer { .. } => "bad answer",
            Error::BadBundle { .. } => "bad bundle",
            Error::MissingLoader => "missing loader",
            Error::NoJava { .. } => "no java",
            Error::JavaTooOld { .. } => "java too old",
            Error::NotJava(_) => "not java",
            Error::BadName(_) => "bad name",
            Error::NameUnkept(_) => "name unkept",
            Error::NamesAlike(_) => "names alike",
            Error::WorldLoadsPrograms(_) => "world loads programs",
            Error::RootFolder => "root folder",
            Error::Link { .. } => "link",
            Error::Exists { .. } => "exists",
            Error::PackBlocked { .. } => "pack blocked",
            Error::Locked { .. } => "locked",
            Error::Unconfirmed { .. } => "unconfirmed",
            Error::NoRecycleBin { .. } => "no recycle bin",
            Error::NoSuchChange => "no such change",
            Error::RootChanged(_) => "root changed",
            Error::Changed { .. } => "changed",
            Error::OtherFolder => "other folder",
            Error::NotTakenBack { .. } => "not taken back",
            Error::BinWouldTake { .. } => "bin would take",
            Error::NotDeleted { .. } => "not deleted",
            Error::LeftInRecycleBin { .. } => "left in the recycle bin",
            Error::InUse { .. } => "in use",
            Error::NotText { .. } => "not text",
            Error::NeedsUtf8 { .. } => "needs utf-8",
            Error::IntoItself { .. } => "into itself",
            Error::EulaNotAccepted => "eula not accepted",
            Error::FolderNotWritable(_) => "folder not writable",
            Error::PathTooLong(_) => "path too long",
            Error::UnsafeFolder(_) => "unsafe folder",
            Error::InstallerFailed { .. } => "installer failed",
            Error::StillRunning => "still running",
            Error::NothingToStart => "nothing to start",
            Error::NotAServer(_) => "not a server",
            Error::NotContent => "not content",
            Error::BadAddress => "bad address",
            Error::UnsuitableFolder(_) => "unsuitable folder",
            Error::BackupFolder { .. } => "backup folder",
            Error::OwnFolder(_) => "own folder",
            Error::HoldsServer(_) => "holds a server",
            Error::HoldsBackups(_) => "holds backups",
            Error::PlaceAway(_) => "place away",
            Error::PlacesDamaged => "places damaged",
            Error::BadPlace(_) => "bad place",
            Error::NotSigned => "not signed",
            Error::BadSchedule(_) => "bad schedule",
            Error::BackupPlace(_) => "backup folder",
            Error::NoWorld => "no world",
            Error::WorldIsLink(_) => "world is a link",
            Error::WorldChanging(_) => "world changing",
            Error::BackupDamaged(_) => "backup damaged",
            Error::BackupUnsettled(_) => "backup unsettled",
            Error::BackupKept => "backup kept",
            Error::UnknownBackup(_) => "unknown backup",
            Error::NoRoom { .. } => "no room for a backup",
            Error::CannotPauseSaving(_) => "cannot pause saving",
            Error::NotSaved(_) => "not saved",
            Error::SavingMayBeOff(_) => "saving may be off",
            Error::NoWorldInBackup => "no world in the backup",
            Error::WorldOfOtherKind(_) => "world of another kind",
            Error::RestoreUnfinished(_) => "restore unfinished",
            Error::CoreChangeRefused(_) => "core change refused",
            Error::CoreUnsettled(_) => "core unsettled",
            Error::CoreDamaged => "core damaged",
            Error::BadLevelFile(_) => "bad level file",
            Error::ListUnreadable { .. } => "list unreadable",
            Error::WorldInUse => "world in use",
            Error::BadArchive(_) => "bad archive",
            Error::BadPack => "bad pack",
            Error::PackWithoutMods => "pack without mods",
            Error::PackKindUnknown => "pack kind unknown",
            Error::BuildGone => "build gone",
            Error::PackOfAnother => "pack of another",
            Error::ContentWaits(_) => "content waits",
            Error::PackUnsettled(_) => "pack unsettled",
            Error::Firewall(why) => match why {
                NotAllowed::Managed => "firewall is managed",
                NotAllowed::AllBlocked => "firewall blocks all",
                NotAllowed::OtherRule => "firewall has another rule",
                NotAllowed::ThisJava => "firewall blocks this java",
                NotAllowed::JavaPlace => "no firewall rule for this java",
                NotAllowed::Changed => "firewall asked for something else",
                NotAllowed::Failed => "firewall",
            },
            Error::NeedsRights { .. } => "needs rights",
            Error::NoRights(_) => "no rights",
            Error::RightsNotTaken => "rights not taken",
            Error::RightsNotPutBack => "rights not put back",
            Error::RightsDeclined => "rights declined",
        }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
