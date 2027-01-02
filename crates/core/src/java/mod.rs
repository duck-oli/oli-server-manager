//! Java the app downloads and keeps for itself, from Mojang or Adoptium. The PC's
//! own Java, `JAVA_HOME` and `PATH` are neither read nor changed.
//!
//! One Java is the folder `<java>/<vendor>-<major>-<jre|jdk>`. It is made in a
//! folder beside it that has a name nobody else makes, and gets its name only once
//! it is whole. While it is made a file in that folder is held open, shared with
//! nobody: what is left of an install that ended is told by that, across programs. It is
//! made by a task of its own, which whoever waits for it can leave: the task then ends
//! what is being written and takes the folder away. One that does not run when a server
//! is to have it, or says that it is of another version, is made again the same way.

mod adoptium;
mod arg_file;
mod mojang;

use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use futures_util::future::join;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Foundation::{ERROR_BAD_EXE_FORMAT, ERROR_EXE_MACHINE_TYPE_MISMATCH};
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

use crate::backup::place::holds_backups;
use crate::files::handles::is_link;
use crate::http::{Artifact, Fetch, Http};
use crate::model::{JavaChoice, JavaVendor};
use crate::paths::{Paths, is_file_name};
use crate::provider::https;
use crate::store::{holds_server, log_kept};
use crate::{Error, Result};

pub(crate) use arg_file::arg_file_words;
pub use mojang::mojang_component;

const ADOPTIUM_API: &str = "https://api.adoptium.net";
/// Most bytes the files of one Java may have together: several times the largest JDK.
const MAX_UNPACKED: u64 = 2 << 30;
/// Most files and folders of one Java. The largest JDK has a few thousand.
const MAX_ENTRIES: usize = 20_000;
/// The list of its files that a Java is given, a name and a size on each line, so
/// that one that went or was cut short is noticed.
const FILES: &str = "mcsm-files";
/// How long `java -version` may take.
const PROBE_LIMIT: Duration = Duration::from_secs(10);
/// How much of each stream of `java -version` is read for the version.
const PROBE_OUTPUT: u64 = 64 * 1024;
/// Windows' flag that keeps a console program from opening a window.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// How often, and how far apart, a folder that cannot be renamed yet is tried
/// again. Virus scanners hold new programs open for a while.
const RENAME_TRIES: u32 = 50;
const RENAME_WAIT: Duration = Duration::from_millis(100);
/// What follows the name of a Java in the name of the folder it is made in, before
/// a number of its own.
const STAGE: &str = ".mcsm-stage-";
/// The file in that folder that is held open while the Java is made. It comes first and
/// goes last: what is left of the folder is known by it.
const HELD: &str = "held";
/// How long a Java has to be in use to be taken for that, and how often it is looked at.
const IN_USE_LIMIT: Duration = Duration::from_millis(500);
const IN_USE_WAIT: Duration = Duration::from_millis(10);
/// How often and how long the folder a Java was made in is tried to be removed.
const REMOVE_TRIES: u32 = 10;
const REMOVE_WAIT: Duration = Duration::from_millis(50);
/// What the PC's own Java is set up with, which is not for ours.
const FOREIGN: [&str; 4] = [
    "CLASSPATH",
    "JAVA_TOOL_OPTIONS",
    "JDK_JAVA_OPTIONS",
    "_JAVA_OPTIONS",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JavaNeed {
    /// Enough to run a server.
    Run,
    /// Building one requires a JDK, which only Adoptium has here.
    Build,
}

/// An installed Java.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JavaHome {
    pub exe: PathBuf,
    pub vendor: JavaVendor,
    pub major: u32,
}

/// The kind of a Java folder.
#[derive(Debug, Clone, Copy)]
enum Image {
    Jre,
    Jdk,
}

impl Image {
    fn name(self) -> &'static str {
        match self {
            Image::Jre => "jre",
            Image::Jdk => "jdk",
        }
    }

    /// The kinds that meet a need, the preferred one first.
    fn meeting(need: JavaNeed) -> &'static [Image] {
        match need {
            JavaNeed::Run => &[Image::Jre, Image::Jdk],
            JavaNeed::Build => &[Image::Jdk],
        }
    }
}

/// A Java a publisher has: the folder it goes to and the file it starts from.
#[derive(Clone)]
struct Package {
    folder: String,
    major: u32,
    source: Source,
}

#[derive(Clone)]
enum Source {
    /// The list of Mojang's files, and what is in it once it was read.
    Mojang(Artifact, Option<mojang::Tree>),
    /// Adoptium's zip.
    Adoptium(Artifact),
}

/// How a need is met.
enum Choice {
    Installed(JavaHome),
    Download(JavaVendor, Package),
    /// The installed one is of no use, and this is what takes its place.
    Anew(JavaHome, Package, Fault),
}

/// A Java that `JavaStore::prepare` found or asked its publisher about.
pub struct Prepared {
    choice: Choice,
    /// Whose Java was asked for, the first choice first.
    vendors: &'static [JavaVendor],
    major: u32,
    need: JavaNeed,
    size: u64,
}

impl Prepared {
    /// How much there is to download: 0 if the Java is installed.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Whether `fetch` downloads it, which takes a while.
    pub fn downloads(&self) -> bool {
        !matches!(self.choice, Choice::Installed(_))
    }
}

/// The Java folder and what is in it.
///
/// One store owns its folder: calls for one Java share a download only within
/// one store, and two stores would get in each other's way. The app runs once
/// and keeps a single store.
#[derive(Debug)]
pub struct JavaStore {
    root: PathBuf,
    /// Where the list of servers is: a folder that has one in it is not touched.
    state: PathBuf,
    mojang_list: String,
    adoptium_api: String,
    /// The downloads under way, by folder name.
    downloads: Downloads,
    /// The folders whose Java was got anew and did not run either: something of
    /// this PC is in the way, which the next download would meet too.
    hopeless: Arc<Mutex<HashSet<String>>>,
    /// The folders whose publisher sent a Java of another version. It is not
    /// asked again.
    others: Arc<Mutex<HashSet<String>>>,
}

impl JavaStore {
    pub fn new(paths: &Paths) -> JavaStore {
        JavaStore {
            root: paths.java.clone(),
            state: paths.state.clone(),
            mojang_list: mojang::LIST.to_string(),
            adoptium_api: ADOPTIUM_API.to_string(),
            downloads: Downloads::default(),
            hopeless: Arc::default(),
            others: Arc::default(),
        }
    }

    /// Replaces where Mojang's list and Adoptium's API are asked for, so that
    /// tests need no network.
    pub fn with_sources(mut self, mojang_list: &str, adoptium_api: &str) -> JavaStore {
        self.mojang_list = mojang_list.to_string();
        self.adoptium_api = adoptium_api.to_string();
        self
    }

    /// The installed Java that meets the need. A JDK runs servers too; building
    /// takes Adoptium's JDK, whatever `vendor` says.
    pub fn find(&self, vendor: JavaVendor, major: u32, need: JavaNeed) -> Option<JavaHome> {
        let vendor = match need {
            JavaNeed::Run => vendor,
            JavaNeed::Build => JavaVendor::Adoptium,
        };
        Image::meeting(need).iter().find_map(|image| {
            let name = folder(vendor, major, *image);
            self.put_back(&name);
            let exe = java_exe(&self.root.join(name));
            exe.is_file().then_some(JavaHome { exe, vendor, major })
        })
    }

    /// The installed Java a start of a server of `vendor` may come to run
    /// with, as far as that is told without asking the publishers: that of
    /// `vendor`, or of the other one, which stands in where `vendor` has none
    /// of this version or cannot be asked.
    pub fn may_run_with(&self, vendor: JavaVendor, major: u32) -> Option<JavaHome> {
        let need = JavaNeed::Run;
        let mut vendors = vendors_of(need, vendor).iter();
        vendors.find_map(|&vendor| self.find(vendor, major, need))
    }

    /// Gives the Java of the folder `name` its name again where it was moved out
    /// of the way for a new one and neither has it: the exchange could not be
    /// ended then.
    fn put_back(&self, name: &str) {
        let target = self.root.join(name);
        let aside = aside_of(&target);
        if !aside.is_dir() || refuse_server(&self.state, &aside).is_err() {
            return;
        }
        // So that no exchange begins meanwhile. One that is under way moves them itself.
        let Turn::Lead(_lead) = self.downloads.join(name) else {
            return;
        };
        if target.exists() {
            return;
        }
        if let Err(error) = std::fs::rename(&aside, &target) {
            tracing::warn!(kind = ?error.kind(), "a Java cannot be put back yet");
        }
    }

    /// `find`, downloading the Java first if it is not there. Where `vendor` has
    /// no such major version the other one is taken, which the answer says.
    /// Where `vendor` cannot be asked, a Java to run with is also taken from the
    /// other one, but only one that is installed already.
    ///
    /// Calls for one Java at the same time share one download and its result.
    /// Cancelling one of them leaves the others to go on.
    ///
    /// `on` gets the bytes downloaded and the full size. The count never goes
    /// back.
    pub async fn ensure(
        &self,
        http: &Http,
        vendor: JavaVendor,
        major: u32,
        need: JavaNeed,
        on: &(dyn Fn(u64, Option<u64>) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<JavaHome> {
        let vendors = vendors_of(need, vendor);
        let choice = self.choose(http, vendors, major, need, cancel).await?;
        let found = Prepared {
            choice,
            vendors,
            major,
            need,
            size: 0,
        };
        self.fetch(http, &found, on, cancel).await
    }

    /// The first half of `ensure`: finds the Java or asks its publisher, and
    /// learns how much there is to download.
    pub async fn prepare(
        &self,
        http: &Http,
        vendor: JavaVendor,
        major: u32,
        need: JavaNeed,
        cancel: &CancellationToken,
    ) -> Result<Prepared> {
        let vendors = vendors_of(need, vendor);
        self.prepare_of(http, vendors, major, need, cancel).await
    }

    async fn prepare_of(
        &self,
        http: &Http,
        vendors: &'static [JavaVendor],
        major: u32,
        need: JavaNeed,
        cancel: &CancellationToken,
    ) -> Result<Prepared> {
        let mut choice = self.choose(http, vendors, major, need, cancel).await?;
        let size = match &mut choice {
            Choice::Installed(_) => 0,
            Choice::Download(_, package) | Choice::Anew(_, package, _) => {
                self.size_of(http, package, cancel).await?
            }
        };
        Ok(Prepared {
            choice,
            vendors,
            major,
            need,
            size,
        })
    }

    /// `prepare` for a Java that a server is about to be started or made with:
    /// an installed one that does not run is to be got anew. While a program runs
    /// from it, or where no new one can be had, it is left and used as it is. But
    /// one that says it is of another version is never used: the next vendor's is
    /// taken then.
    pub async fn prepare_to_run(
        &self,
        http: &Http,
        vendor: JavaVendor,
        major: u32,
        need: JavaNeed,
        cancel: &CancellationToken,
    ) -> Result<Prepared> {
        let vendors = vendors_of(need, vendor);
        self.prepare_of_to_run(http, vendors, major, need, cancel)
            .await
    }

    async fn prepare_of_to_run(
        &self,
        http: &Http,
        mut vendors: &'static [JavaVendor],
        major: u32,
        need: JavaNeed,
        cancel: &CancellationToken,
    ) -> Result<Prepared> {
        loop {
            let mut prepared = self.prepare_of(http, vendors, major, need, cancel).await?;
            let Choice::Installed(java) = &prepared.choice else {
                return Ok(prepared);
            };
            let java = java.clone();
            let Some(fault) = fault(home_of(&java.exe), major).await else {
                return Ok(prepared);
            };
            if let Some((package, size)) = self.anew(http, &java, cancel).await? {
                prepared.choice = Choice::Anew(java, package, fault);
                prepared.size = size;
                return Ok(prepared);
            }
            if fault == Fault::DoesNotRun {
                return Ok(prepared);
            }
            vendors = after(vendors, java.vendor);
        }
    }

    /// What takes the place of `java`, which is of no use, and its size.
    async fn anew(
        &self,
        http: &Http,
        java: &JavaHome,
        cancel: &CancellationToken,
    ) -> Result<Option<(Package, u64)>> {
        let jdk = folder(java.vendor, java.major, Image::Jdk);
        let (name, need) = match self.root.join(&jdk).join("bin/java.exe") == java.exe {
            true => (jdk, JavaNeed::Build),
            false => (folder(java.vendor, java.major, Image::Jre), JavaNeed::Run),
        };
        let home = self.root.join(&name);
        let known = lock(&self.hopeless).contains(&name) || lock(&self.others).contains(&name);
        if known {
            return Ok(None);
        }
        let in_use = cancel.run_until_cancelled(stays_in_use(&home)).await;
        if in_use.ok_or(Error::Cancelled)? {
            return Ok(None);
        }
        tracing::warn!(folder = %name, "a Java is of no use and is got anew");
        let asked = async {
            let package = self.package(http, java.vendor, java.major, need).await?;
            // Only what takes the same place: `find` would give the broken one.
            let Some(mut package) = package.filter(|package| package.folder == name) else {
                return Ok(None);
            };
            let size = self.size_of(http, &mut package, cancel).await?;
            Ok(Some((package, size)))
        };
        let asked: Result<_> = cancel
            .run_until_cancelled(asked)
            .await
            .ok_or(Error::Cancelled)?;
        match asked {
            Err(Error::Cancelled) => Err(Error::Cancelled),
            Err(error) => {
                tracing::warn!(kind = error.kind(), "a Java of no use stays");
                Ok(None)
            }
            found => found,
        }
    }

    /// How much there is to download of `package`. Mojang's list is read for that.
    async fn size_of(
        &self,
        http: &Http,
        package: &mut Package,
        cancel: &CancellationToken,
    ) -> Result<u64> {
        match &mut package.source {
            Source::Mojang(manifest, known) => {
                // As a Java itself: by a task that sees to its end, whoever goes.
                let folder = StageDir::new(&self.root, &self.state, &package.folder)?;
                let failed = folder.path.clone();
                let (http, manifest) = (http.clone(), manifest.clone());
                let stop = cancel.child_token();
                let _stop_when_dropped = stop.clone().drop_guard();
                let reading = tokio::spawn(async move {
                    let tree = mojang::read(&http, &manifest, &folder.path, &stop).await;
                    let _ = tokio::task::spawn_blocking(move || drop(folder)).await;
                    tree
                });
                let read = reading.await;
                let tree = read.map_err(|error| file_error(&failed, io::Error::other(error)))??;
                Ok(known.insert(tree).total)
            }
            Source::Adoptium(zip) => Ok(zip.size.unwrap_or(0)),
        }
    }

    /// The other half of `ensure`: downloads what `prepare` found, without
    /// asking the publisher again. `on` is told what `ensure` tells it.
    pub async fn fetch(
        &self,
        http: &Http,
        prepared: &Prepared,
        on: &(dyn Fn(u64, Option<u64>) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<JavaHome> {
        self.meet(http, prepared, &Progress::new(on), cancel).await
    }

    async fn choose(
        &self,
        http: &Http,
        vendors: &'static [JavaVendor],
        major: u32,
        need: JavaNeed,
        cancel: &CancellationToken,
    ) -> Result<Choice> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        for &vendor in vendors {
            if let Some(java) = self.find(vendor, major, need) {
                return Ok(Choice::Installed(java));
            }
            let asked = cancel
                .run_until_cancelled(self.package(http, vendor, major, need))
                .await
                .ok_or(Error::Cancelled)?;
            match asked {
                Ok(Some(package)) if !lock(&self.others).contains(&package.folder) => {
                    return Ok(Choice::Download(vendor, package));
                }
                Ok(_) => {}
                // An installed Java of these vendors will do, and nothing is
                // downloaded: the network may be all that failed. It may be one
                // another call finished meanwhile, `vendor`'s own or, to build
                // with, Adoptium's JDK. That is the Java asked for, so an error
                // would be wrong.
                Err(error) => {
                    return vendors
                        .iter()
                        .find_map(|&other| self.find(other, major, need))
                        .map(Choice::Installed)
                        .ok_or(error);
                }
            }
        }
        Err(Error::NoJava { major })
    }

    async fn meet(
        &self,
        http: &Http,
        found: &Prepared,
        progress: &Progress<'_>,
        cancel: &CancellationToken,
    ) -> Result<JavaHome> {
        let (major, need) = (found.major, found.need);
        let (vendor, error) = match &found.choice {
            Choice::Installed(java) => return Ok(java.clone()),
            Choice::Download(vendor, package) => {
                match self.install(http, package, false, progress, cancel).await {
                    Ok(()) => {
                        return self
                            .find(*vendor, major, need)
                            .ok_or(Error::NoJava { major });
                    }
                    Err(error) if !lock(&self.others).contains(&package.folder) => {
                        return Err(error);
                    }
                    Err(error) => (*vendor, error),
                }
            }
            // The new one takes the name of the old one. Where it cannot, the
            // old one is what there is, if it is of the right version.
            Choice::Anew(java, package, fault) => {
                match self.install(http, package, true, progress, cancel).await {
                    Ok(()) => return Ok(java.clone()),
                    Err(Error::Cancelled) => return Err(Error::Cancelled),
                    Err(error) => {
                        tracing::warn!(kind = error.kind(), "a Java of no use stays");
                        if *fault == Fault::DoesNotRun {
                            return Ok(java.clone());
                        }
                        (java.vendor, error)
                    }
                }
            }
        };
        let rest = after(found.vendors, vendor);
        match self
            .prepare_of_to_run(http, rest, major, need, cancel)
            .await
        {
            Ok(next) => Box::pin(self.meet(http, &next, progress, cancel)).await,
            Err(Error::Cancelled) => Err(Error::Cancelled),
            Err(_) => Err(error),
        }
    }

    /// What `vendor` has to download for the need, or `None` if it has no such
    /// version.
    async fn package(
        &self,
        http: &Http,
        vendor: JavaVendor,
        major: u32,
        need: JavaNeed,
    ) -> Result<Option<Package>> {
        match vendor {
            JavaVendor::Mojang => {
                let list = http.get(&self.mojang_list).await?;
                let manifest = mojang::manifest(&self.mojang_list, &list, major)?;
                Ok(manifest.map(|manifest| Package {
                    folder: folder(vendor, major, Image::Jre),
                    major,
                    source: Source::Mojang(manifest, None),
                }))
            }
            JavaVendor::Adoptium => {
                for &image in Image::meeting(need) {
                    let url = adoptium::assets_url(&self.adoptium_api, major, image.name());
                    let answer = match http.get(&url).await {
                        Err(Error::HttpStatus(404)) => continue,
                        answer => answer?,
                    };
                    if let Some(zip) = adoptium::package(&url, &answer)? {
                        return Ok(Some(Package {
                            folder: folder(vendor, major, image),
                            major,
                            source: Source::Adoptium(zip),
                        }));
                    }
                }
                Ok(None)
            }
        }
    }

    /// Downloads the package, or waits for whoever does. `anew`: in place of an
    /// installed one that is of no use.
    async fn install(
        &self,
        http: &Http,
        package: &Package,
        anew: bool,
        progress: &Progress<'_>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        loop {
            match self.downloads.join(&package.folder) {
                Turn::Lead(lead) => {
                    let lead = Arc::new(lead);
                    let on = |done, total| {
                        progress.report(done, total);
                        lead.report(done, total);
                    };
                    // Another call may have finished it since this one looked.
                    let target = self.root.join(&package.folder);
                    let there = java_exe(&target).is_file()
                        && !(anew && fault(&target, package.major).await.is_some());
                    let result = if there {
                        Ok(())
                    } else {
                        let making = Making {
                            http: http.clone(),
                            root: self.root.clone(),
                            state: self.state.clone(),
                            package: package.clone(),
                            anew,
                            hopeless: self.hopeless.clone(),
                            others: self.others.clone(),
                            lead: lead.clone(),
                        };
                        making.wait(&on, cancel).await
                    };
                    // A cancelled download says nothing to the callers waiting:
                    // letting go without a result makes one of them start anew.
                    if !matches!(result, Err(Error::Cancelled)) {
                        lead.finish(&result);
                    }
                    return result;
                }
                Turn::Follow(mut state) => loop {
                    let now = state.borrow_and_update().clone();
                    if let Some((done, total)) = now.progress {
                        progress.report(done, total);
                    }
                    match now.end {
                        Some(Ok(())) => return Ok(()),
                        Some(Err(error)) => return Err(again(&error)),
                        None if now.is_left => break,
                        None => {}
                    }
                    let changed = cancel
                        .run_until_cancelled(state.changed())
                        .await
                        .ok_or(Error::Cancelled)?;
                    if changed.is_err() && state.borrow().end.is_none() {
                        break;
                    }
                },
            }
        }
    }
}

/// All that a Java is made with, by a task of its own.
struct Making {
    http: Http,
    root: PathBuf,
    state: PathBuf,
    package: Package,
    /// In place of an installed one that is of no use.
    anew: bool,
    hopeless: Arc<Mutex<HashSet<String>>>,
    others: Arc<Mutex<HashSet<String>>>,
    lead: Arc<Lead>,
}

/// Dropped with whoever waits for a Java that is being made: that is stopped then, and
/// the next one who wants it need not wait until it has ended.
struct Leaving {
    stop: CancellationToken,
    lead: Arc<Lead>,
    /// The task has ended, and its end is for all who wait.
    is_over: bool,
}

impl Drop for Leaving {
    fn drop(&mut self) {
        if !self.is_over {
            self.stop.cancel();
            self.lead.let_go();
        }
    }
}

impl Making {
    /// Has a task make the Java, and waits for it. Whoever cancels waits until nothing is
    /// left of it; whoever drops this does not, and the task sees to that alone.
    async fn wait(
        self,
        on: &(dyn Fn(u64, Option<u64>) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<()> {
        let failed = self.root.join(&self.package.folder);
        let (tell, mut told) = mpsc::unbounded_channel();
        let mut leaving = Leaving {
            stop: cancel.child_token(),
            lead: self.lead.clone(),
            is_over: false,
        };
        let stop = leaving.stop.clone();
        let mut making = tokio::spawn(async move {
            // No one may be listening any more.
            let on = |done, total| {
                let _ = tell.send((done, total));
            };
            self.make(&on, &stop).await
        });
        let mut is_cancelled = false;
        let made = loop {
            tokio::select! {
                biased;
                Some((done, total)) = told.recv() => on(done, total),
                () = cancel.cancelled(), if !is_cancelled => {
                    is_cancelled = true;
                    leaving.lead.let_go();
                }
                made = &mut making => break made,
            }
        };
        leaving.is_over = true;
        while let Ok((done, total)) = told.try_recv() {
            on(done, total);
        }
        made.map_err(|error| file_error(&failed, io::Error::other(error)))?
    }

    async fn make(
        self,
        on: &(dyn Fn(u64, Option<u64>) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<()> {
        let (http, package) = (&self.http, &self.package);
        let stage = Stage::new(&self.root, &self.state, &package.folder, self.lead.clone())?;
        let (stage, url) = match &package.source {
            Source::Mojang(manifest, known) => {
                let filled = async {
                    let read;
                    let tree = match known {
                        Some(tree) => tree,
                        None => {
                            read = mojang::read(http, manifest, &stage.dir.path, cancel).await?;
                            &read
                        }
                    };
                    mojang::install(http, tree, &stage, on, cancel).await
                };
                if let Err(error) = filled.await {
                    // Many files go with it, and one that is held is waited for: not on
                    // a thread of the network.
                    let _ = tokio::task::spawn_blocking(move || drop(stage)).await;
                    return Err(error);
                }
                (stage, &manifest.url)
            }
            Source::Adoptium(zip) => (
                adoptium::install(http, zip, stage, on, cancel).await?,
                &zip.url,
            ),
        };
        // Before the new one is run: what it writes then is none of its files.
        stage.list_files()?;
        // The one that is there goes only for one that does run, and none is of use
        // that is of another version.
        let known = match version_of(&java_exe(&stage.home)).await {
            Ok(Answer::Version(major)) if major == package.major => None,
            Ok(Answer::Version(_)) => Some(&self.others),
            _ if self.anew => Some(&self.hopeless),
            _ => None,
        };
        if let Some(known) = known {
            lock(known).insert(package.folder.clone());
            return Err(Error::NotJava(java_exe(&stage.target)));
        }
        stage.publish(url, cancel).await
    }
}

/// Why a Java that is there is of no use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    DoesNotRun,
    /// It says that it is of another version.
    OtherVersion,
}

/// What is wrong with the Java of the app in the folder `home`, which is to be of
/// version `major`: it says another one, a file of its list is missing or was cut
/// short, it ran and showed no version, or Windows says that its `java.exe` is no
/// program. One that could not be started just now, or did not answer in time, has
/// shown nothing.
async fn fault(home: &Path, major: u32) -> Option<Fault> {
    let broken = match version_of(&java_exe(home)).await {
        Ok(Answer::Version(of)) if of != major => return Some(Fault::OtherVersion),
        Ok(answer) => matches!(answer, Answer::NotJava),
        Err(Error::Io { source, .. }) => is_no_program(&source),
        Err(_) => false,
    };
    (broken || has_damage(home)).then_some(Fault::DoesNotRun)
}

/// The folder of the Java whose `java.exe` this is.
fn home_of(java_exe: &Path) -> &Path {
    let bin = java_exe.parent().unwrap_or(java_exe);
    bin.parent().unwrap_or(bin)
}

/// Those that come after `vendor`.
fn after(vendors: &'static [JavaVendor], vendor: JavaVendor) -> &'static [JavaVendor] {
    let at = vendors.iter().position(|it| *it == vendor);
    &vendors[at.map_or(vendors.len(), |at| at + 1)..]
}

/// Whether Windows says that a file is no program this PC can run. That does not
/// pass, as a hold or a lack of rights does.
fn is_no_program(error: &io::Error) -> bool {
    let code = error.raw_os_error().map(i32::cast_unsigned);
    matches!(
        code,
        Some(ERROR_BAD_EXE_FORMAT | ERROR_EXE_MACHINE_TYPE_MISMATCH)
    )
}

/// Whether a file of the list of the Java in `home` is missing, or is shorter than
/// the list says. One that is longer was changed on purpose, as `cacerts` with a
/// certificate of the owner's. Each file is looked at, and none is read.
fn has_damage(home: &Path) -> bool {
    // A Java that was got before lists were written has none.
    std::fs::read_to_string(home.join(FILES)).is_ok_and(|list| {
        list.lines().any(|line| {
            // An older list has the names alone. No name has a tab in it.
            let (file, size) = match line.split_once('\t') {
                Some((file, size)) => (file, size.parse::<u64>().ok()),
                None => (line, None),
            };
            match std::fs::metadata(home.join(file)) {
                Ok(found) => size.is_some_and(|size| found.len() < size),
                Err(error) => error.kind() == io::ErrorKind::NotFound,
            }
        })
    })
}

/// What the Java of the app at `java_exe` does when it is asked for its version.
async fn version_of(java_exe: &Path) -> Result<Answer> {
    let mut command = std::process::Command::new(java_exe);
    own_environment(&mut command, java_exe);
    command.arg("-version");
    ask(java_exe, command).await
}

/// The name a Java has while a new one takes its place.
fn aside_of(target: &Path) -> PathBuf {
    target.with_extension("old")
}

/// Whether a program runs from the Java in `home`: what Windows has loaded cannot
/// be opened to be written to. Nothing is written.
fn in_use(home: &Path) -> bool {
    in_use_with(home, |_| {})
}

/// `in_use`, believed only if it stays so. Windows has the `java.exe` that was just asked
/// for its version for some milliseconds after that has ended. All of its files are
/// looked at, which can take a while, so not on the thread of whoever asks.
async fn stays_in_use(home: &Path) -> bool {
    let start = Instant::now();
    let look = || {
        let home = home.to_path_buf();
        tokio::task::spawn_blocking(move || in_use(&home))
    };
    // One that did not come to its end told nothing.
    while look().await.unwrap_or(true) {
        if start.elapsed() >= IN_USE_LIMIT {
            return true;
        }
        tokio::time::sleep(IN_USE_WAIT).await;
    }
    false
}

/// `in_use`, with `before` called with each folder before it is looked through,
/// so that a test can remove one there.
fn in_use_with(home: &Path, before: impl FnMut(&Path)) -> bool {
    let files = match files_under_with(home, before) {
        Ok(files) => files,
        // What cannot be looked through may well have a program that runs, also
        // where a folder in it went meanwhile. Nothing runs from a Java that is
        // not there at all.
        Err(_) => {
            return !std::fs::symlink_metadata(home)
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound);
        }
    };
    files.iter().any(|file| {
        let loaded = file.extension().is_some_and(|extension| {
            extension.eq_ignore_ascii_case("exe") || extension.eq_ignore_ascii_case("dll")
        });
        loaded
            && OpenOptions::new()
                .write(true)
                .open(file)
                .is_err_and(|error| error.kind() != io::ErrorKind::NotFound)
    })
}

/// The files in `dir` and in the folders in it. Links are not followed.
fn files_under(dir: &Path) -> io::Result<Vec<PathBuf>> {
    files_under_with(dir, |_| {})
}

fn files_under_with(dir: &Path, mut before: impl FnMut(&Path)) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        before(&folder);
        for entry in std::fs::read_dir(folder)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                folders.push(entry.path());
            } else if kind.is_file() {
                files.push(entry.path());
            }
        }
    }
    Ok(files)
}

/// Keeps the settings of the PC's own Java from `command`, which runs `java_exe`.
pub(crate) fn own_environment(command: &mut std::process::Command, java_exe: &Path) {
    for name in FOREIGN {
        command.env_remove(name);
    }
    match java_exe.parent().and_then(Path::parent) {
        Some(home) => command.env("JAVA_HOME", home),
        None => command.env_remove("JAVA_HOME"),
    };
}

/// Whose Java serves a need of `vendor`'s, the first that has it first.
fn vendors_of(need: JavaNeed, vendor: JavaVendor) -> &'static [JavaVendor] {
    match (need, vendor) {
        (JavaNeed::Build, _) => &[JavaVendor::Adoptium],
        (JavaNeed::Run, JavaVendor::Mojang) => &[JavaVendor::Mojang, JavaVendor::Adoptium],
        (JavaNeed::Run, JavaVendor::Adoptium) => &[JavaVendor::Adoptium, JavaVendor::Mojang],
    }
}

/// The vendor a server's choice stands for. `None` for a Java the user picked.
pub fn resolve(choice: &JavaChoice, default: JavaVendor, major: u32) -> Option<JavaVendor> {
    match choice {
        // Mojang's Java 8 has had no fixes since 2015.
        JavaChoice::Auto if major == 8 => Some(JavaVendor::Adoptium),
        JavaChoice::Auto => Some(default),
        JavaChoice::Vendor(vendor) => Some(*vendor),
        JavaChoice::Custom { .. } => None,
    }
}

/// The major version of the Java at `java_exe`, which has to be the full path of
/// a program. It is run with `-version`.
pub async fn probe(java_exe: &Path) -> Result<u32> {
    let mut command = std::process::Command::new(java_exe);
    command.arg("-version");
    ask_version(java_exe, command).await
}

/// Whether the Java at `java_exe` starts with this option, as a server would.
pub(crate) async fn starts_with(java_exe: &Path, option: &str) -> bool {
    let mut command = std::process::Command::new(java_exe);
    own_environment(&mut command, java_exe);
    command.args([option, "-version"]);
    ask_version(java_exe, command).await.is_ok()
}

/// What a program did that was asked for its version.
enum Answer {
    Version(u32),
    /// It ended with an error, or told no version of a Java.
    NotJava,
    /// It did not answer in time.
    Late,
}

/// Runs `command`, which has the Java at `java_exe` tell its version.
async fn ask_version(java_exe: &Path, command: std::process::Command) -> Result<u32> {
    match ask(java_exe, command).await? {
        Answer::Version(major) => Ok(major),
        Answer::NotJava | Answer::Late => Err(Error::NotJava(java_exe.to_path_buf())),
    }
}

/// `ask_version`, telling one that is no Java from one that is late. An error if
/// it could not be started.
async fn ask(java_exe: &Path, command: std::process::Command) -> Result<Answer> {
    let failed = |source| Error::Io {
        path: java_exe.to_path_buf(),
        source,
    };
    // A bare name would be searched for on the PC, and a script would be handed
    // to another program.
    let program = java_exe
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"));
    if !(java_exe.is_absolute() && program) {
        return Err(failed(io::ErrorKind::InvalidInput.into()));
    }
    let mut child = tokio::process::Command::from(command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .kill_on_drop(true)
        .spawn()
        .map_err(failed)?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let answer = async {
        let (out, err) = join(head(stdout), head(stderr)).await;
        (child.wait().await, out, err)
    };
    let answered = tokio::time::timeout(PROBE_LIMIT, answer).await;
    let Ok((status, out, err)) = answered else {
        // Waited for, so that nothing is left running.
        if let Err(source) = child.kill().await {
            tracing::warn!(kind = %source.kind(), "cannot stop a Java that did not answer");
        }
        return Ok(Answer::Late);
    };
    if !status.map_err(failed)?.success() {
        return Ok(Answer::NotJava);
    }
    let major = parse_major(&String::from_utf8_lossy(&err))
        .or_else(|| parse_major(&String::from_utf8_lossy(&out)));
    Ok(major.map_or(Answer::NotJava, Answer::Version))
}

/// The first `PROBE_OUTPUT` bytes of a stream. The rest is read and dropped, so
/// that the program is not held up.
async fn head(pipe: Option<impl AsyncRead + Unpin>) -> Vec<u8> {
    let mut kept = Vec::new();
    if let Some(pipe) = pipe {
        let mut start = pipe.take(PROBE_OUTPUT);
        // A broken pipe just ends what there is to read.
        let _ = start.read_to_end(&mut kept).await;
        let _ = tokio::io::copy(&mut start.into_inner(), &mut tokio::io::sink()).await;
    }
    kept
}

/// The major version in what `java -version` prints: 8 for `1.8.0_513`, 25 for
/// `25.0.5`. Only the line Java begins with `java version` or `openjdk version`
/// is read: other programs have version lines too.
pub fn parse_major(version_output: &str) -> Option<u32> {
    version_output.lines().find_map(|line| {
        let rest = ["java version \"", "openjdk version \""]
            .iter()
            .find_map(|start| line.strip_prefix(start))?;
        let (version, _) = rest.split_once('"')?;
        let mut numbers = version.split(|c: char| !c.is_ascii_digit());
        match numbers.next()?.parse().ok()? {
            1 => numbers.next()?.parse().ok(),
            major => Some(major),
        }
    })
}

fn folder(vendor: JavaVendor, major: u32, image: Image) -> String {
    let vendor = match vendor {
        JavaVendor::Mojang => "mojang",
        JavaVendor::Adoptium => "adoptium",
    };
    format!("{vendor}-{major}-{}", image.name())
}

fn java_exe(home: &Path) -> PathBuf {
    home.join("bin").join("java.exe")
}

/// An address read from the answer at `from`: encrypted if that one was.
fn onward(from: &str, to: String) -> Result<String> {
    if from.starts_with("https:") {
        https(from, to)
    } else {
        Ok(to)
    }
}

/// A `/` separated path from outside, if every part of it is an ordinary name:
/// it then stays inside the folder it is joined to.
///
/// A part with a `~` before a digit is not ordinary. Some drives give a long name
/// a second one such as `PROGRA~1`, so two different paths of a list could be
/// one file, which comparing names does not show. No Java has such a file.
fn relative(name: &str) -> Option<PathBuf> {
    let short = |part: &str| {
        part.as_bytes()
            .windows(2)
            .any(|pair| pair[0] == b'~' && pair[1].is_ascii_digit())
    };
    name.split('/')
        .map(|part| (is_file_name(part) && !short(part)).then_some(part))
        .collect()
}

/// A path as Windows compares it: in upper case, character by character. A
/// character whose upper case is more than one stays as it is.
pub(crate) fn windows_name(path: &Path) -> PathBuf {
    let upper = |c: char| {
        let mut upper = c.to_uppercase();
        match (upper.next(), upper.next()) {
            (Some(upper), None) => upper,
            _ => c,
        }
    };
    path.to_string_lossy()
        .chars()
        .map(upper)
        .collect::<String>()
        .into()
}

/// Everything the paths of a list put somewhere: the entries themselves and the
/// folders they are in.
pub(crate) struct Places(HashSet<PathBuf>);

impl Places {
    /// Takes each path with whether it is a file. `Err` with one that would land
    /// on another: two entries of one name, or an entry inside a file.
    pub(crate) fn of<'a>(
        entries: impl Iterator<Item = (&'a Path, bool)>,
    ) -> Result<Places, &'a Path> {
        let entries: Vec<_> = entries
            .map(|(path, file)| (path, windows_name(path), file))
            .collect();
        let mut taken = HashSet::new();
        let mut files = HashSet::new();
        for (path, name, file) in &entries {
            if !taken.insert(name.clone()) {
                return Err(path);
            }
            if *file {
                files.insert(name.as_path());
            }
        }
        for (path, name, _) in &entries {
            for folder in name.ancestors().skip(1) {
                if files.contains(folder) {
                    return Err(path);
                }
                taken.insert(folder.to_path_buf());
            }
        }
        Ok(Places(taken))
    }

    fn holds(&self, path: &Path) -> bool {
        self.0.contains(&windows_name(path))
    }
}

fn file_error(path: &Path, source: io::Error) -> Error {
    match source.kind() {
        io::ErrorKind::StorageFull => Error::DiskFull { need: None },
        _ => Error::Io {
            path: path.to_path_buf(),
            source,
        },
    }
}

/// Removes the file or folder at `path`, if there is one. Links are removed, not
/// followed.
fn remove(path: &Path) -> Result<()> {
    let removed = std::fs::symlink_metadata(path).and_then(|found| {
        if found.is_file() {
            std::fs::remove_file(path)
        } else {
            std::fs::remove_dir_all(path)
        }
    });
    match removed {
        Err(source) if source.kind() != io::ErrorKind::NotFound => Err(file_error(path, source)),
        _ => Ok(()),
    }
}

/// Takes away the folders in which a Java was being made when the app ended or
/// could not remove them. None of them is ever taken for a Java: one has its
/// name only when it is whole.
///
/// Only a folder that is surely such a one, and that nobody makes a Java in any
/// more, also no other program with the same folder of Javas: one with exactly the
/// name this app gives, whose file can be opened alone. One without that file goes only
/// if nothing at all is in it. A link is never followed, and anything else that lies
/// there is not the app's to remove, nor are the `<name>.tmp` of versions before: nothing
/// tells whose those are.
///
/// Waits for the disk, so it is for a thread that nobody waits for. A Java that is asked for
/// meanwhile is not disturbed.
pub fn sweep(paths: &Paths) {
    sweep_by(paths, |dir| std::fs::remove_dir(dir));
}

fn sweep_by(paths: &Paths, remove_empty: impl Fn(&Path) -> io::Result<()>) {
    let (root, state) = (&paths.java, &paths.state);
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        // The entry's own type: a link is no folder of ours.
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        if !is_stage(&name.to_string_lossy()) {
            continue;
        }
        let dir = entry.path();
        match is_let_go(&dir) {
            Some(true) if refuse_server(state, &dir).is_ok() => {
                if remove_stage(&dir, || {}).is_err() {
                    tracing::warn!(folder = %name.display(), "cannot remove a partial Java");
                }
            }
            Some(_) => {}
            None => {
                // A Java is begun in it just now, if somebody has it. Nobody waits for
                // this one: who wants a folder meanwhile takes another.
                let Some(_mine) = Reserved::new(dir.clone()) else {
                    continue;
                };
                if is_let_go(&dir).is_none() {
                    // Windows removes only one that is empty.
                    drop(remove_empty(&dir));
                }
            }
        }
    }
}

/// The folders for a Java that are being made and have no file yet, by which they are known,
/// and the one that is swept. Never locked while the disk is asked for anything.
static RESERVED: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Mutex::default);

/// A folder that nobody else in this program makes or sweeps, as long as this is kept.
struct Reserved(PathBuf);

impl Reserved {
    /// `None` if somebody has it.
    fn new(dir: PathBuf) -> Option<Reserved> {
        let is_free = lock(&RESERVED).insert(dir.clone());
        is_free.then(|| Reserved(dir))
    }

    /// The first that is free.
    fn first(mut dirs: impl Iterator<Item = PathBuf>) -> Reserved {
        dirs.find_map(Reserved::new).expect("names without end")
    }
}

impl Drop for Reserved {
    fn drop(&mut self) {
        lock(&RESERVED).remove(&self.0);
    }
}

/// Whether a folder of this name is one a Java is made in: the name of a Java of this
/// app, and what it puts behind.
fn is_stage(name: &str) -> bool {
    let is_java = |name: &str| {
        let mut parts = name.split('-');
        let vendor = parts
            .next()
            .is_some_and(|it| it == "mojang" || it == "adoptium");
        let major = parts.next().is_some_and(|it| {
            (1..=3).contains(&it.len()) && it.bytes().all(|digit| digit.is_ascii_digit())
        });
        let image = parts.next().is_some_and(|it| it == "jre" || it == "jdk");
        vendor && major && image && parts.next().is_none()
    };
    let Some((java, number)) = name.split_once(STAGE) else {
        return false;
    };
    let is_digit = |it| matches!(it, b'0'..=b'9' | b'a'..=b'f');
    is_java(java) && number.len() == 32 && number.bytes().all(is_digit)
}

/// Removes the folder a Java was made in, with its file last: as long as anything is
/// left, the next start knows it by that. `let_go` is called before the file goes.
fn remove_stage(stage: &Path, let_go: impl FnOnce()) -> Result<()> {
    let failed = |source| file_error(stage, source);
    let entries = match std::fs::read_dir(stage) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        entries => entries.map_err(failed)?,
    };
    for entry in entries {
        let entry = entry.map_err(failed)?;
        if entry.file_name() != HELD {
            remove(&entry.path())?;
        }
    }
    let_go();
    remove(&stage.join(HELD))?;
    std::fs::remove_dir(stage).map_err(failed)
}

/// Whether nobody holds the file of the folder a Java is made in. `None` where it
/// has none: it ended before it had one, or is about to get it, or it is not ours. A link
/// in its place is not the app's, wherever it leads.
fn is_let_go(stage: &Path) -> Option<bool> {
    use std::os::windows::fs::OpenOptionsExt as _;
    // Shared with nobody: it opens only if nobody else has it.
    match OpenOptions::new()
        .write(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(stage.join(HELD))
    {
        Ok(held) => {
            let found = held.metadata();
            Some(found.is_ok_and(|found| found.is_file() && !is_link(&found)))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(_) => Some(false),
    }
}

/// Fails if a server is in the folder at `dir`, which is to be removed, or the
/// backups of one: as for every folder of the app that goes with all in it.
fn refuse_server(state: &Path, dir: &Path) -> Result<()> {
    if holds_server(state, dir)? {
        log_kept();
        return Err(Error::HoldsServer(dir.to_path_buf()));
    }
    if holds_backups(dir)? {
        tracing::warn!("a folder of a Java stays: the backups of a server are in it");
        return Err(Error::HoldsBackups(dir.to_path_buf()));
    }
    Ok(())
}

/// A folder something of a Java is made in. Dropping it removes what is left there.
struct StageDir {
    path: PathBuf,
    state: PathBuf,
    /// Open and shared with nobody while the folder is needed: by it another program
    /// with the same folder of Javas knows that this one is not left over.
    held: Option<std::fs::File>,
}

impl StageDir {
    /// For the Java that is to have the name `folder`.
    fn new(root: &Path, state: &Path, folder: &str) -> Result<StageDir> {
        use std::os::windows::fs::OpenOptionsExt as _;
        // A name that nobody else makes, and no two installs alike.
        let reserved = Reserved::first(std::iter::repeat_with(|| {
            let number = uuid::Uuid::new_v4().simple();
            root.join(format!("{folder}{STAGE}{number}"))
        }));
        let dir = reserved.0.clone();
        let path = dir.join(HELD);
        let hold = || {
            std::fs::create_dir_all(&dir)?;
            let mut file = OpenOptions::new();
            file.write(true).create_new(true).share_mode(0).open(&path)
        };
        let held = hold().or_else(|error| match error.kind() {
            // Another program has just started, and swept the folder while it was empty.
            io::ErrorKind::NotFound => hold(),
            _ => Err(error),
        });
        let held = held.map_err(|source| {
            // Nothing is in it.
            let _ = std::fs::remove_dir(&dir);
            file_error(&path, source)
        })?;
        Ok(StageDir {
            path: dir,
            state: state.to_path_buf(),
            held: Some(held),
        })
    }
}

/// Where a Java is made, and the name it is to have.
struct Stage {
    dir: StageDir,
    /// Where the Java's own files go, inside `dir`.
    home: PathBuf,
    target: PathBuf,
    /// Whether it may still have the name.
    lead: Arc<Lead>,
}

impl Stage {
    fn new(root: &Path, state: &Path, folder: &str, lead: Arc<Lead>) -> Result<Stage> {
        let target = root.join(folder);
        // It is to be removed. Known now rather than after the download.
        refuse_server(state, &target)?;
        let dir = StageDir::new(root, state, folder)?;
        let home = dir.path.join("home");
        std::fs::create_dir(&home).map_err(|source| file_error(&home, source))?;
        Ok(Stage {
            dir,
            home,
            target,
            lead,
        })
    }

    /// Writes down which files the Java has and how long each is, see
    /// [`has_damage`].
    fn list_files(&self) -> Result<()> {
        let failed = |source| file_error(&self.home, source);
        let mut list = String::new();
        for file in files_under(&self.home).map_err(failed)? {
            if let Ok(within) = file.strip_prefix(&self.home) {
                let size = std::fs::metadata(&file).map_err(failed)?.len();
                list.push_str(&within.to_string_lossy());
                list.push('\t');
                list.push_str(&size.to_string());
                list.push('\n');
            }
        }
        std::fs::write(self.home.join(FILES), list).map_err(failed)
    }

    /// Gives the Java its name, replacing a broken one, unless cancelled first.
    /// `url` is where it came from. What has the name already makes way only if
    /// nothing runs from it, and comes back if the new one cannot have it.
    async fn publish(self, url: &str, cancel: &CancellationToken) -> Result<()> {
        if !java_exe(&self.home).is_file() {
            return Err(Error::BadAnswer {
                url: url.to_string(),
                reason: "no bin/java.exe".to_string(),
            });
        }
        // Before the old folder goes: a cancelled call changes nothing.
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        refuse_server(&self.dir.state, &self.target)?;
        if !self.target.exists() {
            return self.take_name(cancel).await;
        }
        let in_use = cancel.run_until_cancelled(stays_in_use(&self.target)).await;
        if in_use.ok_or(Error::Cancelled)? {
            return Err(self.busy());
        }
        // From here on nobody else may begin before this has ended.
        let staying = self.lead.stay().ok_or(Error::Cancelled)?;
        // A task of its own: once the old one is out of the way, this goes on to
        // its end also when whoever asked for it gives up.
        let target = self.target.clone();
        let exchange = async move {
            let _staying = staying;
            self.take_place().await
        };
        tokio::spawn(exchange)
            .await
            .map_err(|error| file_error(&target, io::Error::other(error)))?
    }

    /// Moves what has the name out of the way and gives the new Java the name. If
    /// that cannot be done, the old one gets it back, or stays where it is until
    /// the next look for it.
    async fn take_place(self) -> Result<()> {
        let aside = aside_of(&self.target);
        // Left by an earlier exchange.
        refuse_server(&self.dir.state, &aside)?;
        remove(&aside)?;
        std::fs::rename(&self.target, &aside).map_err(|_| self.busy())?;
        let named = self.take_name(&CancellationToken::new()).await;
        if named.is_ok() {
            if remove(&aside).is_err() {
                tracing::warn!("what was left of a Java stays for now");
            }
        } else if std::fs::rename(&aside, &self.target).is_err() {
            tracing::warn!("a Java cannot be put back yet");
        }
        named
    }

    fn busy(&self) -> Error {
        file_error(&self.target, io::ErrorKind::ResourceBusy.into())
    }

    async fn take_name(&self, cancel: &CancellationToken) -> Result<()> {
        let mut tries = 1;
        loop {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            // Not once the next one has begun, which would find this one in its way.
            let staying = self.lead.stay().ok_or(Error::Cancelled)?;
            let renamed = std::fs::rename(&self.home, &self.target);
            drop(staying);
            match renamed {
                Err(error)
                    if error.kind() == io::ErrorKind::PermissionDenied && tries < RENAME_TRIES =>
                {
                    tries += 1;
                    // Cut short by a cancel, which is seen above.
                    cancel
                        .run_until_cancelled(tokio::time::sleep(RENAME_WAIT))
                        .await;
                }
                result => return result.map_err(|source| file_error(&self.target, source)),
            }
        }
    }
}

impl Drop for StageDir {
    fn drop(&mut self) {
        if refuse_server(&self.state, &self.path).is_err() {
            return;
        }
        let mut held = self.held.take();
        let mut remove = || remove_stage(&self.path, || drop(held.take()));
        // A file that a virus scanner looks at is let go in a moment. What stays
        // then goes at the next start.
        let mut removed = remove();
        for _ in 0..REMOVE_TRIES {
            if removed.is_ok() {
                break;
            }
            std::thread::sleep(REMOVE_WAIT);
            removed = remove();
        }
        if removed.is_err() {
            // The name only: the folders can hold the user's name.
            let name = self.path.file_name().unwrap_or_default();
            tracing::warn!(folder = %name.display(), "cannot remove a partial Java");
        }
    }
}

/// What a caller's `on` is told: never less than before, though a retried
/// download, or one taken over from another caller, starts at 0 again.
struct Progress<'a> {
    on: &'a (dyn Fn(u64, Option<u64>) + Send + Sync),
    highest: Mutex<u64>,
}

impl<'a> Progress<'a> {
    fn new(on: &'a (dyn Fn(u64, Option<u64>) + Send + Sync)) -> Progress<'a> {
        Progress {
            on,
            highest: Mutex::new(0),
        }
    }

    fn report(&self, done: u64, total: Option<u64>) {
        // Held over the call, so that reports arrive in order.
        let mut highest = lock(&self.highest);
        *highest = done.max(*highest);
        (self.on)(*highest, total);
    }
}

/// How a shared download stands.
#[derive(Debug, Clone, Default)]
struct State {
    progress: Option<(u64, Option<u64>)>,
    end: Option<Result<(), Arc<Error>>>,
    /// Whoever led it has gone, and what is on its way is only taken away again.
    is_left: bool,
}

type Running = Arc<Mutex<HashMap<String, watch::Receiver<State>>>>;

/// The downloads under way, so that each Java is downloaded by one caller.
#[derive(Debug, Default)]
struct Downloads(Running);

/// What a caller does about a download.
enum Turn {
    Lead(Lead),
    Follow(watch::Receiver<State>),
}

impl Downloads {
    fn join(&self, folder: &str) -> Turn {
        let mut running = lock(&self.0);
        if let Some(state) = running.get(folder) {
            return Turn::Follow(state.clone());
        }
        let (state, watched) = watch::channel(State::default());
        running.insert(folder.to_string(), watched);
        Turn::Lead(Lead {
            running: self.0.clone(),
            folder: folder.to_string(),
            state,
            stays: Mutex::default(),
        })
    }
}

/// The one caller downloading a folder. Dropping it lets another one start.
struct Lead {
    running: Running,
    folder: String,
    state: watch::Sender<State>,
    stays: Mutex<Stays>,
}

/// Whether a download can be let go of.
#[derive(Debug, Default)]
struct Stays {
    /// How many things are being done with the name that nobody may come between.
    count: u32,
    /// It was let go of meanwhile, which is done after them.
    is_left: bool,
}

/// Dropped, also by an error or a panic, when the name is as it is to be.
struct Staying(Arc<Lead>);

impl Drop for Staying {
    fn drop(&mut self) {
        let mut stays = lock(&self.0.stays);
        stays.count -= 1;
        let goes = stays.count == 0 && stays.is_left;
        drop(stays);
        if goes {
            self.0.let_go();
        }
    }
}

impl Lead {
    /// Whether `running` still has this one for the folder.
    fn leads(&self, running: &HashMap<String, watch::Receiver<State>>) -> bool {
        let mine = self.state.subscribe();
        let there = running.get(&self.folder);
        there.is_some_and(|state| state.same_channel(&mine))
    }

    /// Keeps others from starting on the folder until what is given is dropped. `None` if
    /// one could have. No lock is held meanwhile: a drive can take long.
    fn stay(self: &Arc<Self>) -> Option<Staying> {
        let running = lock(&self.running);
        if !self.leads(&running) {
            return None;
        }
        lock(&self.stays).count += 1;
        Some(Staying(self.clone()))
    }

    /// Lets another one start though this one has not ended yet, or as soon as it does
    /// not have to stay any more.
    fn let_go(&self) {
        let mut running = lock(&self.running);
        let mut stays = lock(&self.stays);
        stays.is_left = true;
        if stays.count == 0 && self.leads(&running) {
            running.remove(&self.folder);
            self.state.send_modify(|state| state.is_left = true);
        }
    }

    fn report(&self, done: u64, total: Option<u64>) {
        self.state
            .send_modify(|state| state.progress = Some((done, total)));
    }

    /// Hands the result to the callers waiting.
    fn finish(&self, result: &Result<()>) {
        // Removed first: a caller arriving from now on starts anew.
        self.leave();
        let end = result.as_ref().map_err(|e| Arc::new(again(e))).copied();
        self.state.send_modify(|state| state.end = Some(end));
    }

    fn leave(&self) {
        let mut running = lock(&self.running);
        if self.leads(&running) {
            running.remove(&self.folder);
        }
    }
}

impl Drop for Lead {
    fn drop(&mut self) {
        self.leave();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // What is guarded stays whole whatever a panic interrupts.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The same error for another caller of a shared download.
fn again(error: &Error) -> Error {
    match error {
        Error::Offline => Error::Offline,
        Error::HttpStatus(status) => Error::HttpStatus(*status),
        Error::Request(reason) => Error::Request(reason.clone()),
        Error::HashMismatch { file } => Error::HashMismatch { file: file.clone() },
        Error::DiskFull { need } => Error::DiskFull { need: *need },
        Error::BadAnswer { url, reason } => Error::BadAnswer {
            url: url.clone(),
            reason: reason.clone(),
        },
        Error::Io { path, source } => Error::Io {
            path: path.clone(),
            source: io::Error::new(source.kind(), source.to_string()),
        },
        other => Error::Io {
            path: PathBuf::new(),
            source: io::Error::other(other.to_string()),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::os::windows::fs::OpenOptionsExt;

    use super::*;

    /// Longer than anything here takes on a busy PC.
    const LONG: Duration = Duration::from_secs(60);

    /// A stage for the folder `java` under `root`, with a `java.exe` in it.
    fn made(root: &Path) -> Stage {
        let Turn::Lead(lead) = Downloads::default().join("java") else {
            panic!("nothing else is downloading");
        };
        let stage = Stage::new(root, root, "java", Arc::new(lead)).unwrap();
        std::fs::create_dir(stage.home.join("bin")).unwrap();
        std::fs::write(java_exe(&stage.home), b"new").unwrap();
        stage
    }

    #[test]
    fn a_path_cannot_step_out_with_dots() {
        for name in ["..", ".", "a/..", "a/../b", "a/...", "a/b.."] {
            assert_eq!(relative(name), None, "{name}");
        }
    }

    #[test]
    fn a_path_cannot_look_like_a_short_name() {
        for name in ["LONGNA~1.TXT", "lib/ABCDEF~12", "a/PROGRA~1/b", "~0"] {
            assert_eq!(relative(name), None, "{name}");
        }
        for name in ["a~b", "file~", "~", "1~", "a~/1", "lib/a..b.jar"] {
            assert!(relative(name).is_some(), "{name}");
        }
    }

    #[tokio::test]
    async fn a_cancelled_publish_leaves_the_old_folder() {
        let root = tempfile::tempdir().unwrap();
        let stage = made(root.path());
        // Broken: it has no `java.exe`.
        let old = root.path().join("java").join("release");
        std::fs::create_dir(root.path().join("java")).unwrap();
        std::fs::write(&old, b"the old one").unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();

        let result = stage.publish("url", &cancel).await;

        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        assert_eq!(std::fs::read(old).unwrap(), b"the old one");
    }

    #[tokio::test]
    async fn cancel_ends_a_publish_that_is_held_up() {
        let root = tempfile::tempdir().unwrap();
        let stage = made(root.path());
        // Held open as a virus scanner does: it may be deleted meanwhile, but
        // its folder cannot be renamed.
        let held = stage.home.join("held");
        std::fs::write(&held, b"held").unwrap();
        let scanner = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1 | 4) // others may read and delete
            .open(&held)
            .unwrap();
        let cancel = CancellationToken::new();
        {
            let mut publishing = std::pin::pin!(stage.publish("url", &cancel));
            // Publishing waits only after a rename that failed, so one poll
            // that does not end it says that there was one.
            let first = std::future::poll_fn(|context| {
                std::task::Poll::Ready(publishing.as_mut().poll(context))
            })
            .await;
            assert!(first.is_pending(), "{first:?}");

            cancel.cancel();
            let result = publishing.await;

            assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        }
        // Still held, and neither folder is left.
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
        drop(scanner);
    }

    /// A stage whose new Java cannot take its name yet: a file of it is held as
    /// a virus scanner does.
    fn held_up(root: &Path, folder: &str) -> (Stage, std::fs::File) {
        let Turn::Lead(lead) = Downloads::default().join(folder) else {
            panic!("nothing else is downloading");
        };
        let stage = Stage::new(root, root, folder, Arc::new(lead)).unwrap();
        std::fs::create_dir(stage.home.join("bin")).unwrap();
        std::fs::write(java_exe(&stage.home), b"new").unwrap();
        let scanner = held(&stage.home.join("held"));
        (stage, scanner)
    }

    fn held(path: &Path) -> std::fs::File {
        std::fs::write(path, b"held").unwrap();
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1 | 4) // others may read and delete
            .open(path)
            .unwrap()
    }

    /// Goes on with `publishing` until the old `exe` is out of the way, which is once all of
    /// the old Java was looked through: on a busy PC that takes a while.
    async fn until_aside(
        mut publishing: std::pin::Pin<&mut impl Future<Output = Result<()>>>,
        exe: &Path,
    ) {
        let begun = Instant::now();
        while exe.exists() {
            assert!(begun.elapsed() < LONG, "the old one is not moved");
            tokio::select! {
                result = &mut publishing => panic!("{result:?}"),
                () = tokio::time::sleep(Duration::from_millis(5)) => {}
            }
        }
    }

    fn old_java(root: &Path, folder: &str) {
        let exe = java_exe(&root.join(folder));
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(exe, b"old").unwrap();
    }

    /// Whoever asks can do something else meanwhile, also if nothing holds it.
    #[tokio::test]
    async fn whether_a_java_is_in_use_is_not_looked_at_on_the_thread_that_asks() {
        let root = tempfile::tempdir().unwrap();
        old_java(root.path(), "java");
        let home = root.path().join("java");
        let mut looking = std::pin::pin!(stays_in_use(&home));
        let first =
            std::future::poll_fn(|context| std::task::Poll::Ready(looking.as_mut().poll(context)));
        assert!(first.await.is_pending());
        assert!(!looking.await);
    }

    /// As Windows does for a moment with a program that has just ended.
    #[tokio::test]
    async fn an_old_java_that_is_held_for_a_moment_makes_way_and_one_that_stays_held_does_not() {
        for is_let_go in [true, false] {
            let root = tempfile::tempdir().unwrap();
            old_java(root.path(), "java");
            let exe = java_exe(&root.path().join("java"));
            let stage = made(root.path());
            let program = OpenOptions::new()
                .read(true)
                .share_mode(1 | 4) // others may read and delete, not write
                .open(&exe)
                .unwrap();
            let cancel = CancellationToken::new();
            let mut publishing = std::pin::pin!(stage.publish("url", &cancel));
            // For as long as some looks take, which find it held.
            let first = tokio::time::timeout(IN_USE_LIMIT / 4, publishing.as_mut()).await;
            assert!(first.is_err(), "{first:?}");
            let program = (!is_let_go).then_some(program);

            let result = publishing.await;

            assert_eq!(result.is_ok(), is_let_go, "{result:?}");
            let expected: &[u8] = if is_let_go { b"new" } else { b"old" };
            assert_eq!(std::fs::read(&exe).unwrap(), expected);
            drop(program);
        }
    }

    /// A start or an install that is given up drops what it waits for.
    #[tokio::test]
    async fn an_exchange_goes_on_when_whoever_asked_for_it_gives_up() {
        let root = tempfile::tempdir().unwrap();
        old_java(root.path(), "java");
        let (stage, scanner) = held_up(root.path(), "java");
        let exe = java_exe(&root.path().join("java"));
        let cancel = CancellationToken::new();
        {
            let publishing = std::pin::pin!(stage.publish("url", &cancel));
            until_aside(publishing, &exe).await;
        }
        drop(scanner);

        let begun = Instant::now();
        while !exe.exists() && begun.elapsed() < LONG {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
    }

    fn store_at(home: &Path) -> (Paths, JavaStore) {
        let paths = Paths::with_roots(&home.join("home"), &home.join("local"));
        std::fs::create_dir_all(&paths.java).unwrap();
        let store = JavaStore::new(&paths);
        (paths, store)
    }

    /// A stage for `folder` with half a Java in it.
    fn half(paths: &Paths, folder: &str) -> Stage {
        let Turn::Lead(lead) = Downloads::default().join(folder) else {
            panic!("nothing else is downloading");
        };
        let stage = Stage::new(&paths.java, &paths.state, folder, Arc::new(lead)).unwrap();
        std::fs::create_dir(stage.home.join("bin")).unwrap();
        std::fs::write(java_exe(&stage.home), b"half").unwrap();
        stage
    }

    #[test]
    fn what_a_broken_download_left_goes_at_the_next_start_and_is_no_java() {
        let home = tempfile::tempdir().unwrap();
        let (paths, _) = store_at(home.path());
        old_java(&paths.java, "mojang-25-jre");
        // As a program that was ended: nothing is removed, and its file is let go.
        let mut stage = std::mem::ManuallyDrop::new(half(&paths, "mojang-17-jre"));
        drop(stage.dir.held.take());
        assert!(stage.dir.path.is_dir());
        // One that ended before it had its file.
        let empty = format!("mojang-21-jre{STAGE}{}", "0".repeat(32));
        std::fs::create_dir(paths.java.join(&empty)).unwrap();

        // Who starts does not wait for it.
        let store = JavaStore::new(&paths);
        assert!(stage.dir.path.exists());
        assert!(paths.java.join(&empty).exists());

        sweep(&paths);

        assert!(!stage.dir.path.exists());
        assert!(!paths.java.join(&empty).exists());
        assert!(java_exe(&paths.java.join("mojang-25-jre")).exists());
        assert_eq!(store.find(JavaVendor::Mojang, 17, JavaNeed::Run), None);
    }

    /// What holds a file longer than is waited for leaves the folder there, and the next
    /// start still knows whose it is.
    #[test]
    fn a_stage_that_cannot_go_at_once_goes_at_the_next_start() {
        let home = tempfile::tempdir().unwrap();
        let (paths, _) = store_at(home.path());
        let stage = half(&paths, "mojang-17-jre");
        let tmp = stage.dir.path.clone();
        let file = OpenOptions::new()
            .read(true)
            .share_mode(1) // others may read, not delete
            .open(java_exe(&stage.home))
            .unwrap();
        drop(stage);
        assert!(tmp.join(HELD).exists());
        drop(file);

        sweep(&paths);

        assert!(!tmp.exists());
    }

    /// The sweep is on another thread than who asks for a Java.
    #[test]
    fn a_java_that_is_begun_while_it_is_swept_is_not_disturbed() {
        let home = tempfile::tempdir().unwrap();
        let (paths, _) = store_at(home.path());
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(std::sync::atomic::Ordering::SeqCst) {
                    sweep(&paths);
                }
            });
            let made = std::panic::catch_unwind(|| {
                for _ in 0..500 {
                    let stage = half(&paths, "mojang-17-jre");
                    assert_eq!(std::fs::read(java_exe(&stage.home)).unwrap(), b"half");
                }
            });
            done.store(true, std::sync::atomic::Ordering::SeqCst);
            made.unwrap();
        });
    }

    /// The disk does not answer the sweep, which has one without a file in its hands.
    #[test]
    fn a_java_is_begun_while_the_sweep_hangs_at_the_disk() {
        use std::sync::mpsc::channel;
        let home = tempfile::tempdir().unwrap();
        let (paths, _) = store_at(home.path());
        let left = paths
            .java
            .join(format!("mojang-21-jre{STAGE}{}", "0".repeat(32)));
        std::fs::create_dir_all(&left).unwrap();
        let (reached, at_the_disk) = channel();
        let (go_on, answer) = channel::<()>();
        let (begun, is_begun) = channel();
        let paths = &paths;
        std::thread::scope(|scope| {
            scope.spawn(move || {
                sweep_by(paths, |dir| {
                    reached.send(()).unwrap();
                    // Also if the test fails: what would answer is gone then.
                    let _ = answer.recv();
                    std::fs::remove_dir(dir)
                });
            });
            at_the_disk.recv().unwrap();
            scope.spawn(move || {
                let stage = half(paths, "mojang-17-jre");
                let _ = begun.send(std::fs::read(java_exe(&stage.home)).unwrap());
            });
            let made = is_begun.recv_timeout(Duration::from_secs(10));
            drop(go_on);
            assert_eq!(made.unwrap(), b"half");
        });
        assert!(!left.exists());
    }

    #[test]
    fn a_folder_is_made_or_swept_by_one_at_a_time() {
        let home = tempfile::tempdir().unwrap();
        let (paths, _) = store_at(home.path());
        let of = |digit: &str| {
            let name = format!("mojang-21-jre{STAGE}{}", digit.repeat(32));
            paths.java.join(name)
        };
        let (one, two) = (of("1"), of("2"));
        std::fs::create_dir_all(&one).unwrap();

        let made = Reserved::new(one.clone()).unwrap();
        sweep(&paths);
        assert!(one.exists(), "a Java is begun in it");
        let next = Reserved::first([one.clone(), two.clone()].into_iter());
        assert_eq!(next.0, two);
        drop(made);

        let broke = std::panic::catch_unwind(|| {
            let _made = Reserved::new(one.clone()).unwrap();
            panic!("as where it is made");
        });
        assert!(broke.is_err());
        sweep(&paths);
        assert!(!one.exists());
        // Who has made one has given its name back.
        let stage = half(&paths, "mojang-17-jre");
        assert!(Reserved::new(stage.dir.path.clone()).is_some());
    }

    /// Another program, as the manager beside the launcher, can make a Java in the
    /// same folder at this very moment.
    #[test]
    fn a_java_that_another_is_making_is_not_taken_away() {
        let home = tempfile::tempdir().unwrap();
        let (paths, _) = store_at(home.path());
        let stage = half(&paths, "mojang-17-jre");
        // Whatever lies in it, also what would go before the file that is held.
        std::fs::write(stage.dir.path.join("a.zip"), b"packed").unwrap();

        sweep(&paths);

        assert_eq!(std::fs::read(java_exe(&stage.home)).unwrap(), b"half");
        assert_eq!(
            std::fs::read(stage.dir.path.join("a.zip")).unwrap(),
            b"packed"
        );
    }

    /// A folder is the app's to remove only if that is proved, by its name and its file.
    /// How old it is says nothing.
    #[test]
    fn a_folder_that_is_not_known_to_be_the_apps_stays_however_old() {
        let home = tempfile::tempdir().unwrap();
        let (paths, _) = store_at(home.path());
        let number = "0123456789abcdef0123456789abcdef";
        let theirs = [
            "holiday.tmp".to_owned(),
            // As versions before named theirs, and as someone may name a copy.
            "mojang-21-jre.tmp".to_owned(),
            // Without the file that is held.
            format!("mojang-21-jre{STAGE}{}", "1".repeat(32)),
            // With one, and of another name.
            format!("holiday{STAGE}{number}"),
            format!("mojang-21-jre{STAGE}short"),
            format!("mojang-21-jre{STAGE}{}", number.to_uppercase()),
            format!("my-mojang-21-jre{STAGE}{number}"),
        ];
        for (at, name) in theirs.iter().enumerate() {
            let folder = paths.java.join(name);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("photo.jpg"), b"the only one").unwrap();
            if at > 2 {
                std::fs::write(folder.join(HELD), b"").unwrap();
            }
            let folder = OpenOptions::new()
                .write(true)
                .custom_flags(0x0200_0000) // a folder is opened so
                .open(&folder)
                .unwrap();
            let long_ago = std::time::SystemTime::now() - Duration::from_secs(1_000_000);
            folder.set_modified(long_ago).unwrap();
        }
        // One that holds a server, with all that makes it one of the app's.
        let server = paths.java.join(format!("adoptium-21-jdk{STAGE}{number}"));
        std::fs::create_dir_all(server.join("world")).unwrap();
        std::fs::write(server.join(HELD), b"").unwrap();
        std::fs::write(server.join("server.json"), b"{}").unwrap();
        std::fs::write(server.join("world").join("level.dat"), b"the only one").unwrap();
        // A link to a folder is never followed.
        let outside = home.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join(HELD), b"").unwrap();
        std::fs::write(outside.join("kept.txt"), b"kept").unwrap();
        let link = paths.java.join(format!("mojang-8-jre{STAGE}{number}"));
        let linked = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&outside)
            .output()
            .unwrap();
        assert!(linked.status.success(), "{linked:?}");

        sweep(&paths);

        for name in &theirs {
            assert!(paths.java.join(name).join("photo.jpg").exists(), "{name}");
        }
        assert!(server.join("world").join("level.dat").exists());
        assert_eq!(std::fs::read(outside.join("kept.txt")).unwrap(), b"kept");
    }

    /// The folder is taken away, and what a link in it leads to stays.
    #[test]
    fn a_sweep_follows_no_link_that_is_in_a_stage() {
        let home = tempfile::tempdir().unwrap();
        let (paths, _) = store_at(home.path());
        let outside = home.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("kept.txt"), b"kept").unwrap();
        let mut stage = std::mem::ManuallyDrop::new(half(&paths, "mojang-17-jre"));
        for link in [stage.dir.path.join("a"), stage.home.join("lib")] {
            let linked = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .args([&link, &outside])
                .output()
                .unwrap();
            assert!(linked.status.success(), "{linked:?}");
        }
        drop(stage.dir.held.take());

        sweep(&paths);

        assert!(!stage.dir.path.exists());
        assert_eq!(std::fs::read(outside.join("kept.txt")).unwrap(), b"kept");
    }

    #[test]
    fn a_link_in_the_place_of_the_held_file_proves_nothing() {
        let home = tempfile::tempdir().unwrap();
        let (paths, _) = store_at(home.path());
        let outside = home.path().join("outside");
        std::fs::write(&outside, b"kept").unwrap();
        let folder = format!("mojang-21-jre{STAGE}{}", "0".repeat(32));
        let folder = paths.java.join(folder);
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("photo.jpg"), b"the only one").unwrap();
        if let Err(error) = std::os::windows::fs::symlink_file(&outside, folder.join(HELD)) {
            // Windows lets only some users make one.
            println!("not tried: {error}");
            return;
        }

        sweep(&paths);

        assert!(folder.join("photo.jpg").exists());
        assert_eq!(std::fs::read(outside).unwrap(), b"kept");
    }

    /// Once another one could have begun, this one takes no name any more; and while it
    /// exchanges the installed one, no other begins.
    #[tokio::test]
    async fn a_java_that_was_left_takes_no_name_and_one_that_is_exchanged_is_not_left() {
        let root = tempfile::tempdir().unwrap();
        let downloads = Downloads::default();
        let lead = |folder| match downloads.join(folder) {
            Turn::Lead(lead) => Some(Arc::new(lead)),
            Turn::Follow(_) => None,
        };
        let cancel = CancellationToken::new();
        for old in [false, true] {
            let first = lead("java").unwrap();
            let stage = Stage::new(root.path(), root.path(), "java", first.clone()).unwrap();
            std::fs::create_dir(stage.home.join("bin")).unwrap();
            std::fs::write(java_exe(&stage.home), b"new").unwrap();
            if old {
                old_java(root.path(), "java");
            }
            first.let_go();
            let next = lead("java").expect("the next one can begin");
            let result = stage.publish("url", &cancel).await;
            assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
            assert_eq!(java_exe(&root.path().join("java")).exists(), old);
            // Nor does the first take the place of the next with it.
            drop(first);
            assert!(lead("java").is_none());
            // Meanwhile nobody waits: neither who lets go nor who wants another one.
            let staying = next.stay().unwrap();
            next.let_go();
            assert!(lead("java").is_none());
            assert!(lead("another").is_some());
            // Also when that ends with a panic.
            let ended = std::thread::spawn(move || {
                let _staying = staying;
                panic!("as is to be");
            });
            assert!(ended.join().is_err());
            assert!(lead("java").is_some());
        }
    }

    #[tokio::test]
    async fn an_old_java_that_cannot_be_put_back_at_once_is_put_back_at_the_next_look() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&home.path().join("home"), &home.path().join("local"));
        let store = JavaStore::new(&paths);
        let folder = "mojang-25-jre";
        old_java(&paths.java, folder);
        let (stage, scanner) = held_up(&paths.java, folder);
        let cancel = CancellationToken::new();
        let mut publishing = std::pin::pin!(stage.publish("url", &cancel));
        until_aside(publishing.as_mut(), &java_exe(&paths.java.join(folder))).await;
        // Now the old one is held too, where it was moved to.
        let aside = paths.java.join(format!("{folder}.old"));
        let other = held(&aside.join("held"));

        let result = publishing.await;

        assert!(result.is_err(), "{result:?}");
        assert_eq!(std::fs::read(java_exe(&aside)).unwrap(), b"old");
        assert_eq!(store.find(JavaVendor::Mojang, 25, JavaNeed::Run), None);
        drop((scanner, other));
        let found = store.find(JavaVendor::Mojang, 25, JavaNeed::Run).unwrap();
        assert_eq!(std::fs::read(found.exe).unwrap(), b"old");
        assert!(!aside.exists());
    }

    #[test]
    fn a_java_that_cannot_be_looked_through_counts_as_in_use() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("java");
        std::fs::create_dir_all(home.join("lib")).unwrap();
        assert!(!in_use(&home));
        // A folder that no one else may list.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .custom_flags(0x0200_0000) // a folder
            .open(home.join("lib"))
            .unwrap();

        assert!(in_use(&home));

        drop(held);
        assert!(!in_use(&root.path().join("gone")));
    }

    /// Only the Java's own folder may be gone with nothing running from it.
    #[test]
    fn a_folder_that_vanishes_while_it_is_looked_through_counts_as_in_use() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("java");
        std::fs::create_dir_all(home.join("lib")).unwrap();
        let lib = home.join("lib");

        let in_use = in_use_with(&home, |folder| {
            if folder == lib {
                std::fs::remove_dir(folder).unwrap();
            }
        });

        assert!(in_use);
    }

    #[test]
    fn an_encrypted_list_leads_to_encrypted_addresses_only() {
        let from = "https://example.com/all.json";
        assert!(onward(from, "https://example.com/a".into()).is_ok());
        for to in ["http://example.com/a", "file:///C:/a", "a"] {
            let result = onward(from, to.into());
            assert!(matches!(result, Err(Error::BadAnswer { .. })), "{to}");
        }
    }
}
