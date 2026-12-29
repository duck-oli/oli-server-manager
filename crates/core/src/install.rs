//! Installing a server: everything is made in a folder of its own beside the
//! other servers, which gets its name only once the server is whole.

mod core;
mod journal;
mod log4j;
pub(crate) mod private;
mod stage;
pub(crate) mod tool;
mod workshop;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use futures_util::future::join;
use sha2::{Digest, Sha256};
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::config::{InitLimits, Lister, SettingsSource, save_changes};
use crate::cores::{self, Bounds, CoreKey, CoreList, Cores};
use crate::http::{Hash, Http, hex};
use crate::java::{JavaNeed, JavaStore, Prepared, probe, resolve};
use crate::jobs::Providers;
use crate::model::{
    ArclightLoader, JavaChoice, JavaVendor, LaunchSpec, Server, ServerConfig, ServerKind,
};
use crate::paths::{Paths, is_file_name};
use crate::plans::{PlanStore, Plans};
use crate::provider::{
    InstallPlan, LaunchDetect, Method, Provider, bad_answer, default_build, provider,
};
use crate::run::named_port;
use crate::store::{Store, write_atomic, write_config};
use crate::{CoreCtx, Error, Result};

use workshop::{Site, Workshop};

pub(crate) use self::core::{
    CoreWant, Ready, core_into, forget_core, java_major_of, note_core, noted_core,
};
pub(crate) use journal::{HOLDER, noted};
pub use log4j::{Log4jFix, log4j_fix, may_have_log4j_hole};
pub(crate) use log4j::{log4j_option, write_log4j_file};
pub use stage::clean_leftovers;
pub(crate) use stage::{Stage, remove, remove_patiently};
// For the mod loaders of the launcher, which run installers too.
pub use tool::{command as java_command, run_command};
pub use workshop::build_dir;

/// How many colors `DESIGN.md` has for the tiles of servers.
pub(crate) const TILE_COLORS: usize = 5;

/// What the user chose for a new server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallRequest {
    pub name: String,
    pub kind: ServerKind,
    pub loader: Option<ArclightLoader>,
    pub game: String,
    /// `None` takes the provider's default.
    pub build: Option<String>,
    pub memory_mb: u32,
    pub java: JavaChoice,
    /// Where the server's folder is made. `None` is the one of the app settings.
    pub parent_dir: Option<PathBuf>,
    /// Whether the user ticked the EULA themselves.
    pub eula_accepted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Java,
    Download,
    /// A core that was kept is copied, in place of a download.
    Kept,
    /// An installer or BuildTools runs. The other servers skip it.
    Setup,
    Settings,
    /// The files of the server that is copied are read.
    Copy,
    /// The files of a modpack are downloaded and unpacked.
    Pack,
    Finish,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    Step(Step),
    /// Of everything there is to download. `done` never goes back, and `total`
    /// stays the same once it is known. It is `None` again when the downloads are
    /// over. The files of a modpack are counted anew after those of its server.
    Bytes {
        done: u64,
        total: Option<u64>,
    },
    /// A line an installer printed, for the screen only: it can hold the user's
    /// name.
    Log(String),
    Warning(InstallWarning),
}

/// Something the user should know about a server that was installed all the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallWarning {
    /// The Spigot built here is not the one Spigot built.
    SpigotHashDiffers,
    /// The vendor chosen does not have the Java, so this one's was taken.
    JavaFromOtherVendor(JavaVendor),
    /// The publisher gives no checksum for the file or, with Spigot, for the jar
    /// that was built here.
    NotVerified,
    /// The plans of the server could not be written, so it is not backed up.
    NoBackupPlan,
    /// An added server whose build may be from before the hole in Log4j was closed.
    OldLog4j,
    /// A copy went without this many links, which were not followed.
    LinksLeftOut(u32),
    /// A copy went without this many files that the running server kept to itself.
    FilesLeftOut(u32),
}

/// What installing takes: a `CoreCtx` without the jobs, which can therefore be
/// kept by a job.
#[derive(Clone)]
pub(crate) struct Tools {
    pub(crate) paths: Paths,
    pub(crate) http: Arc<Http>,
    pub(crate) store: Arc<Store>,
    pub(crate) java: Arc<JavaStore>,
    pub(crate) plans: Arc<PlanStore>,
    pub(crate) cores: Arc<Cores>,
    /// Where the server comes from whose settings stand in for those of a
    /// server that lists none.
    pub(crate) providers: Providers,
    pub(crate) init_limits: InitLimits,
}

impl From<&CoreCtx> for Tools {
    fn from(ctx: &CoreCtx) -> Tools {
        Tools {
            paths: ctx.paths.clone(),
            http: ctx.http.clone(),
            store: ctx.store.clone(),
            java: ctx.java.clone(),
            plans: ctx.plans.clone(),
            cores: ctx.cores.clone(),
            providers: ctx.jobs.providers(),
            init_limits: ctx.jobs.init_limits(),
        }
    }
}

/// `Ready`, with what only an install asks about.
struct Gathered {
    ready: Ready,
    /// Why `ready.list` names no files.
    unlisted: Option<Error>,
    /// Where the settings are from, if the server has listed them by now.
    listed: Option<SettingsSource>,
}

/// Installs a server and lists it. Failing, being cancelled or being dropped
/// leaves nothing behind. Only what cannot be removed yet, because something
/// holds it or a program that set it up may still be running, is left for
/// `clean_leftovers` at the next start.
///
/// `tx` holds what was not received yet, so it has to be read while this runs.
pub async fn install(
    ctx: &CoreCtx,
    req: InstallRequest,
    tx: UnboundedSender<Progress>,
    cancel: CancellationToken,
) -> Result<Server> {
    let provider = provider(req.kind, req.loader);
    install_with(ctx, provider.as_ref(), req, tx, cancel).await
}

/// `install` from a given provider.
pub async fn install_with(
    ctx: &CoreCtx,
    p: &dyn Provider,
    req: InstallRequest,
    tx: UnboundedSender<Progress>,
    cancel: CancellationToken,
) -> Result<Server> {
    install_from(&Tools::from(ctx), p, req, tx, cancel).await
}

pub(crate) async fn install_from(
    tools: &Tools,
    p: &dyn Provider,
    req: InstallRequest,
    tx: UnboundedSender<Progress>,
    cancel: CancellationToken,
) -> Result<Server> {
    let want = CoreWant::of(&req);
    let install = Install::new(tools, &req, &want, &tx, &cancel);
    install.run(p).await
}

/// Making one server: its core and its settings in a stage, and then, once all
/// else that goes into it is there, the server of it.
pub(crate) struct Install<'a> {
    making: Making<'a>,
    req: &'a InstallRequest,
}

/// A server whose core and settings are in its stage. It is not one yet: it
/// has no `server.json` and no EULA.
pub(crate) struct Begun {
    config: ServerConfig,
    /// What the app put into the stage as the core.
    pub(crate) core: CoreList,
}

/// What having a core takes.
struct Making<'a> {
    tools: &'a Tools,
    want: &'a CoreWant,
    tx: &'a UnboundedSender<Progress>,
    cancel: &'a CancellationToken,
}

/// A Java of the user's own, and the version it says it is.
struct Own {
    path: PathBuf,
    major: u32,
}

/// The file of a Java of the user's own for a core that runs with Java `needs`.
/// No new server is made with one that is too old for it: it could not be
/// started. For a server there is already, `name` is `None`, and the user was
/// told.
fn fit(own: Option<Own>, needs: u32, name: Option<&str>) -> Result<Option<PathBuf>> {
    match own {
        Some(own) if name.is_some() && own.major < needs => Err(Error::JavaTooOld {
            has: own.major,
            needs,
        }),
        own => Ok(own.map(|own| own.path)),
    }
}

/// The Java an install works with.
struct Javas {
    /// Sets the server up: with BuildTools, the one that builds.
    setup: PathBuf,
    /// Runs the server.
    server: PathBuf,
}

impl<'a> Install<'a> {
    pub(crate) fn new(
        tools: &'a Tools,
        req: &'a InstallRequest,
        want: &'a CoreWant,
        tx: &'a UnboundedSender<Progress>,
        cancel: &'a CancellationToken,
    ) -> Install<'a> {
        Install {
            making: Making {
                tools,
                want,
                tx,
                cancel,
            },
            req,
        }
    }

    async fn run(&self, p: &dyn Provider) -> Result<Server> {
        if !self.req.eula_accepted {
            return Err(Error::EulaNotAccepted);
        }
        let tools = self.making.tools;
        tools.paths.present()?;
        let parent = match &self.req.parent_dir {
            Some(parent) => parent.clone(),
            None => tools.store.settings().servers_dir,
        };
        // Before anything is asked for, so that a folder that will not do is
        // known at once.
        let stage = Stage::new(&tools.paths, &tools.store, &parent)?;
        // Whatever the work holds is let go before its folder is removed, the
        // processes first of all.
        let result = self
            .making
            .cancel
            .run_until_cancelled(self.work(p, &stage))
            .await
            .unwrap_or(Err(Error::Cancelled));
        match result {
            Ok((server, core)) => {
                // Its folder has moved. Nothing is waited for from here on: a
                // caller that lets go now would not learn of the server that is
                // listed.
                drop(stage);
                self.settle(&server.config.id, &core);
                Ok(server)
            }
            Err(error) => {
                stage.discard().await;
                Err(error)
            }
        }
    }

    /// What is written down of a server once it is listed: its core, and how it
    /// is backed up. Nothing is waited for.
    pub(crate) fn settle(&self, id: &str, core: &CoreList) {
        self.note(id, core);
        self.plan_backups(id);
    }

    /// Changing the core later takes away what was put in here. The server is
    /// listed by now, so a failure does not undo it.
    fn note(&self, id: &str, core: &CoreList) {
        if core.files.is_empty() {
            return;
        }
        if note_core(&self.making.tools.paths.state, id, core).is_err() {
            tracing::warn!(server = id, "cannot note the core of a new server");
        }
    }

    /// A server that was made here is backed up from the start; a folder that is
    /// added is not. The server is listed by now, so a failure does not undo it.
    fn plan_backups(&self, id: &str) {
        let written = self.making.tools.plans.change(id, |plans| {
            *plans = Plans::for_new_server();
            Ok(())
        });
        if written.is_err() {
            tracing::warn!("cannot write the plans of a new server: it is not backed up");
            self.making.warn(InstallWarning::NoBackupPlan);
        }
    }

    async fn work(&self, p: &dyn Provider, stage: &Stage) -> Result<(Server, CoreList)> {
        let begun = self.begin(p, stage).await?;
        self.finish(stage, begun, |_| Ok(())).await
    }

    /// Has the core in the stage, and the settings the server lists. Whoever
    /// calls this stops it when it is cancelled, and removes the stage.
    pub(crate) async fn begin(&self, p: &dyn Provider, stage: &Stage) -> Result<Begun> {
        let making = &self.making;
        let tools = making.tools;
        let gathered = making.gather(p, stage, Some(&self.req.name)).await?;
        let core = gathered.ready;
        let mut config = ServerConfig {
            name: self.req.name.clone(),
            memory_mb: self.req.memory_mb,
            color: (tools.store.servers().len() % TILE_COLORS) as u8,
            ..making.config(core.build, core.java_major, core.launch)
        };
        let source = match gathered.listed {
            Some(source) => source,
            // A core that was kept is there, but no settings yet.
            None => {
                making.step(Step::Settings);
                making.list_settings(&config, &core.java, stage).await?.0
            }
        };
        config.settings_ready = source != SettingsSource::NotYet;
        Ok(Begun {
            config,
            core: core.list,
        })
    }

    /// Makes a server of what is in the stage, and lists it. `noted` is called
    /// with what the server is, once all of it is written and before it can be
    /// seen: what is written down there is of a server that may not come to be.
    pub(crate) async fn finish(
        &self,
        stage: &Stage,
        begun: Begun,
        noted: impl FnOnce(&ServerConfig) -> Result<()>,
    ) -> Result<(Server, CoreList)> {
        let making = &self.making;
        let tools = making.tools;
        let Begun { config, core } = begun;
        // Held to the end of this, by which the server is listed with it.
        let port = tools.store.free_port();
        making.step(Step::Finish);

        // Before the EULA is written: no server may get so far as to make a world.
        let eula = stage.dir().join("eula.txt");
        // Only reached with the user's own yes.
        write_atomic(&eula, b"eula=true\n")?;
        write_config(stage.dir(), &config)?;
        // After it: a server without settings starts from those of its version.
        write_port(stage.dir(), port.port())?;
        noted(&config)?;
        let server = stage
            .publish(&tools.store, &self.req.name, making.cancel)
            .await?;
        Ok((server, core))
    }
}

impl Making<'_> {
    /// Has the core in the stage, from the store where it can. `name` is that
    /// of the server, where one is made: then it is seen to that it can be
    /// started where it goes.
    async fn gather(
        &self,
        p: &dyn Provider,
        stage: &Stage,
        name: Option<&str>,
    ) -> Result<Gathered> {
        self.step(Step::Java);
        let want = self.want;
        let (build, plan) = match self.order(p).await {
            Ok((build, plan)) => (build, Ok(plan)),
            // Without the network what is kept of a named build will do.
            Err(error @ (Error::Offline | Error::HttpStatus(500..))) => match &want.build {
                Some(build) => (build.clone(), Err(error)),
                None => return Err(error),
            },
            Err(error) => return Err(error),
        };
        // First of all: with a Java that does not work nothing else is of use.
        let own = match &want.java {
            JavaChoice::Custom { path } => Some(Own {
                major: probe(path).await?,
                path: path.clone(),
            }),
            _ => None,
        };
        let key = CoreKey {
            kind: want.kind,
            loader: want.loader.filter(|_| want.kind == ServerKind::Arclight),
            game: want.game.clone(),
            build: build.clone(),
        };
        let published = plan.as_ref().ok().and_then(published);
        let kept = match self.tools.cores.has(&key, published.as_deref()) {
            true => self.copy_kept(&key, published.clone(), stage).await?,
            false => None,
        };
        match kept {
            Some(mut list) => {
                // What the publisher says of the Java may have been set right.
                if let Ok(plan) = &plan {
                    list.java_major = plan.java_major;
                }
                self.finish_kept(list, own, stage, name).await
            }
            None => {
                self.download_anew(plan?, key, published, own, stage, name)
                    .await
            }
        }
    }

    /// The rest of `gather` for the core that was copied into the stage: only
    /// its Java may be missing.
    async fn finish_kept(
        &self,
        list: CoreList,
        own: Option<Own>,
        stage: &Stage,
        name: Option<&str>,
    ) -> Result<Gathered> {
        self.check_launch(&list.launch, stage, name)?;
        let own = fit(own, list.java_major, name)?;
        let java = self
            .download(list.java_major, own, None, stage.dir())
            .await?;
        self.warn_of_kept(&list);
        Ok(Gathered {
            ready: Ready {
                launch: list.launch.clone(),
                java_major: list.java_major,
                java: java.server,
                build: list.key.build.clone(),
                list,
            },
            unlisted: None,
            listed: None,
        })
    }

    /// The rest of `gather` for a core that is downloaded, made and then kept.
    async fn download_anew(
        &self,
        plan: InstallPlan,
        key: CoreKey,
        published: Option<String>,
        own: Option<Own>,
        stage: &Stage,
        name: Option<&str>,
    ) -> Result<Gathered> {
        if let Some(name) = name {
            self.check_length(&plan, stage, name)?;
        }
        let own = fit(own, plan.java_major, name)?;
        let java = self
            .download(plan.java_major, own, Some(&plan), stage.dir())
            .await?;
        let launch = self.set_up(&plan, &java.setup, stage).await?;
        // An installer says only now what the server is started from.
        self.check_launch(&launch, stage, name)?;
        let config = self.config(key.build.clone(), plan.java_major, launch.clone());
        self.step(Step::Settings);
        // What the server unpacks for itself is of its core too.
        let (source, before) = self.list_settings(&config, &java.server, stage).await?;
        let taken = self
            .take(&key, &launch, plan.java_major, published, stage, before)
            .await?;
        let build = key.build.clone();
        let (list, unlisted) = match taken {
            Ok(list) => (list, None),
            Err(error) => {
                tracing::warn!("the files of a core cannot be listed");
                let list = CoreList {
                    key,
                    files: Vec::new(),
                    launch: launch.clone(),
                    java_major: plan.java_major,
                    published: None,
                };
                (list, Some(error))
            }
        };
        Ok(Gathered {
            ready: Ready {
                launch,
                java_major: plan.java_major,
                java: java.server,
                build,
                list,
            },
            unlisted,
            listed: Some(source),
        })
    }

    /// The settings of what the core becomes, as far as listing them needs any.
    fn config(&self, build: String, java_major: u32, launch: LaunchSpec) -> ServerConfig {
        let want = self.want;
        ServerConfig {
            schema: 1,
            id: Uuid::new_v4().to_string(),
            name: String::new(),
            kind: want.kind,
            loader: want.loader.filter(|_| want.kind == ServerKind::Arclight),
            game: want.game.clone(),
            build,
            java: want.java.clone(),
            java_major,
            memory_mb: 0,
            jvm_args: String::new(),
            launch,
            color: 0,
            settings_ready: false,
        }
    }

    /// Copies the kept core into the stage. `None`, with the folder as it was,
    /// if that cannot be done: then it is to be downloaded.
    async fn copy_kept(
        &self,
        key: &CoreKey,
        published: Option<String>,
        stage: &Stage,
    ) -> Result<Option<CoreList>> {
        self.step(Step::Kept);
        let dir = stage.dir();
        let before = entries(dir)?;
        // Also when this is no longer waited for, the copying ends.
        let stop = self.cancel.child_token();
        let _given_up = stop.clone().drop_guard();
        let (cores, key, to) = (self.tools.cores.clone(), key.clone(), dir.to_path_buf());
        let copying = tokio::task::spawn_blocking(move || {
            cores.copy_as(&key, published.as_deref(), &to, &|_, _| {}, &stop)
        });
        match copying.await {
            Ok(Ok(list)) => return Ok(Some(list)),
            Ok(Err(Error::Cancelled)) => return Err(Error::Cancelled),
            Ok(Err(_)) | Err(_) => {
                tracing::warn!("a kept core cannot be used: it is downloaded anew");
            }
        }
        for name in entries(dir)? {
            if !before.contains(&name) {
                remove_patiently(&dir.join(name)).await?;
            }
        }
        // The downloading starts, and may begin with a Java.
        self.step(Step::Java);
        Ok(None)
    }

    /// Keeps the core that was made in the stage and gives the list of its
    /// files. With a `before`, which a run that did not end well leaves, only
    /// those are kept: what the run added may be half there, and the next server
    /// unpacks it anew. The list is of all that is in the stage either way. That
    /// the core cannot be kept is no matter of the install; why it cannot be
    /// listed is given apart from the cancelling.
    async fn take(
        &self,
        key: &CoreKey,
        launch: &LaunchSpec,
        java_major: u32,
        published: Option<String>,
        stage: &Stage,
        before: Option<BTreeSet<String>>,
    ) -> Result<Result<CoreList>> {
        let stop = self.cancel.child_token();
        let _given_up = stop.clone().drop_guard();
        let cores = self.tools.cores.clone();
        let (key, launch, from) = (key.clone(), launch.clone(), stage.dir().to_path_buf());
        let taking = tokio::task::spawn_blocking(move || {
            let published = published.as_deref();
            let bounds = Bounds {
                only: before.as_ref(),
                stop: &stop,
            };
            match cores.keep_unless(&from, &key, &launch, java_major, published, &bounds) {
                // What was taken in is all there is.
                Ok(list) if bounds.only.is_none() => return Ok(Ok(list)),
                Ok(_) => {}
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(_) => tracing::warn!("a core that was downloaded is not kept"),
            }
            Ok(cores::list_of(&from, &key, &launch, java_major, published))
        });
        taking
            .await
            .unwrap_or_else(|error| Ok(Err(file_error(stage.dir(), io::Error::other(error)))))
    }

    /// What was to be said of the download holds for every server that gets
    /// these files.
    fn warn_of_kept(&self, list: &CoreList) {
        let Some(published) = &list.published else {
            self.warn(InstallWarning::NotVerified);
            return;
        };
        // Of what BuildTools built, `published` names the revision too.
        let Some((rev, sha256)) = published.split_once(' ') else {
            return;
        };
        let jar = spigot_jar(rev);
        let built = list.files.iter().find(|file| file.path == jar);
        if built.is_some_and(|file| !hex(&file.sha256).eq_ignore_ascii_case(sha256)) {
            self.warn(InstallWarning::SpigotHashDiffers);
        }
    }

    async fn list_settings(
        &self,
        config: &ServerConfig,
        java: &Path,
        stage: &Stage,
    ) -> Result<(SettingsSource, Option<BTreeSet<String>>)> {
        let tools = self.tools;
        let lister = Lister {
            http: &tools.http,
            providers: &tools.providers,
            limits: tools.init_limits,
            paths: &tools.paths,
            java,
            installing: true,
            cancel: self.cancel,
            stragglers: stage.stragglers(),
        };
        lister.list_telling(stage.dir(), config).await
    }

    /// Whether the server can be made and started where it goes.
    fn check_length(&self, plan: &InstallPlan, stage: &Stage, name: &str) -> Result<()> {
        let file = plan.artifact.file_name.as_str();
        let built;
        let (tool, server) = match &plan.method {
            Method::RunJar => (None, file),
            Method::Installer { launch, .. } => match launch {
                LaunchDetect::Jar(jar) => (Some(file), jar.as_str()),
                LaunchDetect::ForgeLike => {
                    built = forge_file(self.want.kind, &self.want.game, file);
                    (Some(file), built.as_str())
                }
            },
            // It runs in a folder of its own.
            Method::BuildTools { rev, .. } => {
                built = spigot_jar(rev);
                (None, built.as_str())
            }
        };
        stage.check_length(&self.tools.store, name, tool, server)
    }

    /// `check_length` for what the server is started from, once that is there.
    fn check_launch(&self, launch: &LaunchSpec, stage: &Stage, name: Option<&str>) -> Result<()> {
        let Some(name) = name else {
            return Ok(());
        };
        for file in launch_files(launch) {
            stage.check_length(&self.tools.store, name, None, file)?;
        }
        Ok(())
    }

    /// Looks the build up afresh: its address and checksum may have changed. Gives its
    /// name and what has to be downloaded for it.
    async fn order(&self, p: &dyn Provider) -> Result<(String, InstallPlan)> {
        let http = self.tools.http.as_ref();
        let game = &self.want.game;
        let build = match &self.want.build {
            Some(build) => build.clone(),
            None => {
                let builds = p.builds(http, game).await?;
                if builds.is_empty() {
                    return Err(Error::NoBuild(game.clone()));
                }
                default_build(&builds).id.clone()
            }
        };
        let plan = p.plan(http, game, &build).await?;
        let name = &plan.artifact.file_name;
        // Java reads a name that starts so as something else.
        if !is_file_name(name) || name.starts_with(['-', '@']) {
            let reason = format!("unusable file name {name:?}");
            return Err(bad_answer(&plan.artifact.url, reason));
        }
        Ok((build, plan))
    }

    /// Downloads the Java and, with a `plan`, its file: without one the core is
    /// there already. `own` is the user's Java, if that is to run the server.
    async fn download(
        &self,
        java_major: u32,
        own: Option<PathBuf>,
        plan: Option<&InstallPlan>,
        dir: &Path,
    ) -> Result<Javas> {
        let Tools { http, java, .. } = self.tools;
        let file = plan.map(|plan| &plan.artifact);
        // With BuildTools the jar it builds is what counts.
        let builds = plan.is_some_and(|plan| matches!(plan.method, Method::BuildTools { .. }));

        // All sizes first, so that the progress is one from start to end.
        let file_size = async {
            match file {
                Some(file) => Some(http.size(file).await),
                None => None,
            }
        };
        let (javas, file_size) = join(self.javas(java_major, builds), file_size).await;
        let javas = javas?;
        let java_sizes = javas.iter().map(|(java, _)| Some(java.size()));
        let sizes: Vec<Option<u64>> = java_sizes.chain(file_size).collect();
        // Nothing is counted where nothing is to be downloaded.
        let fetches = file.is_some() || javas.iter().any(|(java, _)| java.size() > 0);
        let meter = fetches.then(|| Meter::new(self.tx, sizes));
        // The Java of a kept core comes after the step that copied it.
        if file.is_none() && fetches {
            self.step(Step::Java);
        }

        let mut homes = Vec::new();
        for (index, (prepared, wanted)) in javas.iter().enumerate() {
            let on = |done, total| {
                if let Some(meter) = &meter {
                    meter.report(index, done, total);
                }
            };
            let home = java.fetch(http, prepared, &on, self.cancel).await?;
            if let Some(meter) = &meter {
                meter.finish(index);
            }
            if home.vendor != *wanted {
                self.warn(InstallWarning::JavaFromOtherVendor(home.vendor));
            }
            homes.push(home.exe);
        }

        if let Some(file) = file {
            self.step(Step::Download);
            if file.hash.is_none() && !builds {
                self.warn(InstallWarning::NotVerified);
            }
            let index = javas.len();
            let on = |done, total| {
                if let Some(meter) = &meter {
                    meter.report(index, done, total);
                }
            };
            let dest = dir.join(&file.file_name);
            http.download(file, &dest, &on, self.cancel).await?;
            if let Some(meter) = &meter {
                meter.finish(index);
            }
        }
        // Nothing after this can tell how much is left.
        if let Some(meter) = &meter {
            meter.close();
        }
        // The first one is the one to set up with and the last one the one the
        // server runs with, if any had to be there. Its own Java comes first.
        let setup = homes.first().cloned().or_else(|| own.clone());
        let server = own.or_else(|| homes.pop());
        match (setup, server) {
            (Some(setup), Some(server)) => Ok(Javas { setup, server }),
            _ => Err(Error::NoJava { major: java_major }),
        }
    }

    /// The managed Java that is needed, each with the vendor it should be from:
    /// first the one to build with, then the one the server runs with.
    async fn javas(&self, major: u32, builds: bool) -> Result<Vec<(Prepared, JavaVendor)>> {
        let Tools {
            http, java, store, ..
        } = self.tools;
        let mut needs = Vec::new();
        if builds {
            needs.push((JavaVendor::Adoptium, JavaNeed::Build));
        }
        let default = store.settings().java_vendor;
        match resolve(&self.want.java, default, major) {
            // Adoptium's JDK, which builds, runs servers too.
            Some(JavaVendor::Adoptium) if !needs.is_empty() => {}
            Some(vendor) => needs.push((vendor, JavaNeed::Run)),
            None => {}
        }
        let mut javas = Vec::new();
        for (vendor, need) in needs {
            let prepared = java
                .prepare_to_run(http, vendor, major, need, self.cancel)
                .await?;
            javas.push((prepared, vendor));
        }
        Ok(javas)
    }

    /// Turns the downloaded file into a server, and says how that is started.
    async fn set_up(&self, plan: &InstallPlan, java: &Path, stage: &Stage) -> Result<LaunchSpec> {
        let dir = stage.dir();
        let file = &plan.artifact.file_name;
        let launch = match &plan.method {
            Method::RunJar => LaunchSpec::Jar { file: file.clone() },
            Method::Installer { args, launch } => {
                self.step(Step::Setup);
                let args: Vec<OsString> = args.iter().map(OsString::from).collect();
                tool::run(
                    java,
                    file,
                    &args,
                    dir,
                    true,
                    &self.tools.paths,
                    self.tx,
                    stage.stragglers(),
                )
                .await?;
                for name in [file.as_str(), &format!("{file}.log"), "installer.log"] {
                    if remove_patiently(&dir.join(name)).await.is_err() {
                        tracing::warn!(file = name, "cannot remove a file of an installer");
                    }
                }
                detect_launch(dir, launch)?
            }
            Method::BuildTools { rev, sha256 } => {
                self.step(Step::Setup);
                self.build(java, file, rev, sha256.as_deref(), stage)
                    .await?
            }
        };
        if launch_files(&launch)
            .iter()
            .any(|file| !dir.join(file).is_file())
        {
            return Err(Error::NothingToStart);
        }
        Ok(launch)
    }

    /// Builds Spigot with the BuildTools `file` in the stage, where the server
    /// goes.
    async fn build(
        &self,
        java: &Path,
        file: &str,
        rev: &str,
        sha256: Option<&str>,
        stage: &Stage,
    ) -> Result<LaunchSpec> {
        let dir = stage.dir();
        let jar = spigot_jar(rev);
        // It becomes a folder, a file and an argument.
        if !is_file_name(rev) || !is_file_name(&jar) || rev.starts_with('-') {
            return Err(Error::UnknownVersion(rev.to_string()));
        }
        let record = self.tools.paths.state.join(journal::RECORD);
        let workshop = Workshop::open(&self.site(rev)?, &record, stage.stragglers())?;
        let (from, to) = (dir.join(file), workshop.dir().join(file));
        let built = async {
            copy_new(&from, &to).map_err(|source| file_error(&to, source))?;
            let args = [
                OsString::from("--rev"),
                rev.into(),
                "--output-dir".into(),
                dir.into(),
            ];
            let stragglers = stage.stragglers();
            // It keeps the user's folder for temporary files, as git and Maven do
            // that it starts.
            tool::run(
                java,
                file,
                &args,
                workshop.dir(),
                false,
                &self.tools.paths,
                self.tx,
                stragglers,
            )
            .await
        }
        .await;
        // Also after a failure.
        workshop.discard().await;
        built?;
        if remove_patiently(&from).await.is_err() {
            tracing::warn!(file, "cannot remove a file of an installer");
        }

        let built = dir.join(&jar);
        if !built.is_file() {
            return Err(Error::NothingToStart);
        }
        let Some(expected) = sha256 else {
            self.warn(InstallWarning::NotVerified);
            return Ok(LaunchSpec::Jar { file: jar });
        };
        let hashing = tokio::task::spawn_blocking(move || {
            sha256_of(&built).map_err(|source| file_error(&built, source))
        });
        let found = hashing
            .await
            .map_err(|error| file_error(Path::new(&jar), io::Error::other(error)))??;
        if !found.eq_ignore_ascii_case(expected) {
            self.warn(InstallWarning::SpigotHashDiffers);
        }
        Ok(LaunchSpec::Jar { file: jar })
    }

    fn site(&self, rev: &str) -> Result<Site> {
        let shared = std::env::var_os("ProgramData").ok_or(Error::MissingEnv("ProgramData"))?;
        Ok(Site::choose(
            &self.tools.paths.buildtools,
            Path::new(&shared),
            rev,
        ))
    }

    fn step(&self, step: Step) {
        self.send(Progress::Step(step));
    }

    fn warn(&self, warning: InstallWarning) {
        self.send(Progress::Warning(warning));
    }

    fn send(&self, progress: Progress) {
        // No one may be listening any more.
        let _ = self.tx.send(progress);
    }
}

/// The entries right in `dir`.
fn entries(dir: &Path) -> Result<Vec<OsString>> {
    let unreadable = |source| file_error(dir, source);
    let found = std::fs::read_dir(dir).map_err(unreadable)?;
    found
        .map(|entry| Ok(entry.map_err(unreadable)?.file_name()))
        .collect()
}

/// What tells this core of a build from another of it: the publisher's checksum
/// and, with Spigot, the revision it is built from. `None` where the publisher
/// gives none, and what is kept will do.
fn published(plan: &InstallPlan) -> Option<String> {
    match &plan.method {
        Method::BuildTools { rev, sha256 } => {
            sha256.as_ref().map(|sha256| format!("{rev} {sha256}"))
        }
        Method::RunJar | Method::Installer { .. } => match &plan.artifact.hash {
            Some(Hash::Md5(hex) | Hash::Sha1(hex) | Hash::Sha256(hex) | Hash::Sha512(hex)) => {
                Some(hex.clone())
            }
            None => None,
        },
    }
}

/// Puts the port into the settings of a new server, unless they name it
/// already: the usual one is what a server takes without being told. Without it
/// there is no server: it would keep a port that another one has.
fn write_port(dir: &Path, port: u16) -> Result<()> {
    if named_port(dir)? != port {
        let change = BTreeMap::from([("server-port".to_string(), port.to_string())]);
        save_changes(dir, &change)?;
    }
    Ok(())
}

/// Copies a file to where nothing is.
fn copy_new(from: &Path, to: &Path) -> io::Result<()> {
    let mut source = File::open(from)?;
    let mut copy = File::create_new(to)?;
    io::copy(&mut source, &mut copy)?;
    Ok(())
}

/// What BuildTools calls the server it builds.
fn spigot_jar(rev: &str) -> String {
    format!("spigot-{rev}.jar")
}

/// What a server is started from.
pub(crate) fn launch_files(launch: &LaunchSpec) -> &[String] {
    match launch {
        LaunchSpec::Jar { file } => std::slice::from_ref(file),
        LaunchSpec::ArgFiles { files } => files,
    }
}

/// The file with the longest path that a server of Forge or NeoForge is started from,
/// as far as the name of its installer tells it: `<name>-<version>-installer.jar`.
fn forge_file(kind: ServerKind, game: &str, installer: &str) -> String {
    let version = installer.strip_suffix("-installer.jar");
    match version.and_then(|name| name.split_once('-')) {
        // Before 1.17 it is a jar in the folder itself.
        Some((name, version)) if log4j_era(game).is_none_or(|era| era >= (1, 17, 0)) => {
            let group = match kind {
                ServerKind::NeoForge => "neoforged",
                _ => "minecraftforge",
            };
            format!("libraries/net/{group}/{name}/{version}/win_args.txt")
        }
        _ => "user_jvm_args.txt".to_string(),
    }
}

/// Adds up the progress of several downloads that follow one another.
pub(crate) struct Meter<'a> {
    tx: &'a UnboundedSender<Progress>,
    counts: Mutex<Counts>,
}

struct Counts {
    /// Of each download, `None` while it is not known.
    sizes: Vec<Option<u64>>,
    /// Bytes of the downloads that are over.
    finished: u64,
    /// The most that was reported.
    highest: u64,
}

impl<'a> Meter<'a> {
    pub(crate) fn new(tx: &'a UnboundedSender<Progress>, sizes: Vec<Option<u64>>) -> Meter<'a> {
        let meter = Meter {
            tx,
            counts: Mutex::new(Counts {
                sizes,
                finished: 0,
                highest: 0,
            }),
        };
        meter.report(0, 0, None);
        meter
    }

    /// Takes how the download at `index` stands, which may start over.
    pub(crate) fn report(&self, index: usize, done: u64, total: Option<u64>) {
        self.update(|counts| {
            let size = &mut counts.sizes[index];
            *size = size.or(total);
            // A size that was announced wrongly must not lead past the end.
            let done = size.map_or(done, |size| done.min(size));
            counts.highest = counts.highest.max(counts.finished + done);
            counts.sizes.iter().copied().sum()
        });
    }

    /// The download at `index` is over, also if it had nothing to report.
    pub(crate) fn finish(&self, index: usize) {
        self.update(|counts| {
            let started = counts.finished;
            let size = *counts.sizes[index].get_or_insert(counts.highest.saturating_sub(started));
            counts.finished = started + size;
            counts.highest = counts.highest.max(counts.finished);
            counts.sizes.iter().copied().sum()
        });
    }

    pub(crate) fn close(&self) {
        self.update(|_| None);
    }

    fn update(&self, change: impl FnOnce(&mut Counts) -> Option<u64>) {
        // Held over the sending, so that reports arrive in order.
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        let total = change(&mut counts);
        let _ = self.tx.send(Progress::Bytes {
            done: counts.highest,
            total,
        });
    }
}

fn sha256_of(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(hex(&digest.finalize()))
}

pub(crate) fn file_error(path: &Path, source: io::Error) -> Error {
    match source.kind() {
        io::ErrorKind::StorageFull => Error::DiskFull { need: None },
        _ => Error::Io {
            path: path.to_path_buf(),
            source,
        },
    }
}

/// Whether a server of this version answers the ping of today, which came with the
/// trial `13w41a` of 1.7. One whose version says nothing is taken for a newer one.
pub(crate) fn pings(game: &str) -> bool {
    if let Some((year, rest)) = game.split_once('w')
        && let (Ok(year), Some(Ok(week))) =
            (year.parse::<u32>(), rest.get(..2).map(str::parse::<u32>))
    {
        return (year, week) >= (13, 41);
    }
    log4j_era(game).is_none_or(|era| era >= (1, 7, 0))
}

/// The release a version is, or was a trial of, as three numbers.
fn log4j_era(game: &str) -> Option<(u32, u32, u32)> {
    // Weekly trials such as `21w40a` name no release. The weeks at which one
    // release's trials end and the next one's begin are not from Mojang, whose
    // advice names releases only.
    if let Some((year, rest)) = game.split_once('w')
        && let Ok(year @ 10..=99) = year.parse::<u32>()
        && let Some(Ok(week)) = rest.get(..2).map(str::parse::<u32>)
    {
        return match (year, week) {
            (..=12, _) | (13, ..=35) => None,
            // The older file also works for the first trials with a newer Log4j,
            // but not the other way round.
            (..=17, ..=42) | (..=16, _) => Some((1, 7, 0)),
            (..=20, ..=44) | (..=19, _) => Some((1, 13, 0)),
            (..=21, _) => Some((1, 17, 0)),
            _ => None,
        };
    }
    match game {
        // Trials made as jokes.
        "1.RV-Pre1" => return Some((1, 9, 0)),
        "3D Shareware v1.34" => return Some((1, 14, 0)),
        _ => {}
    }
    // `1.18-rc1` and `1.14.2 Pre-Release 4` are trials of the release they name.
    let release = game.split(['-', ' ', '_']).next()?;
    let mut numbers = release.split('.').map(str::parse::<u32>);
    let major = numbers.next()?.ok()?;
    let minor = numbers.next()?.ok()?;
    let patch = numbers.next().unwrap_or(Ok(0)).ok()?;
    Some((major, minor, patch))
}

/// Finds what starts the server an installer left in `dir`. Nothing outside of
/// `dir` is accepted, also not by way of a link.
pub fn detect_launch(dir: &Path, how: &LaunchDetect) -> Result<LaunchSpec> {
    match how {
        LaunchDetect::Jar(name) => {
            let file = inside(dir, name, "the install plan")?;
            if dir.join(&file).is_file() {
                Ok(LaunchSpec::Jar { file })
            } else {
                Err(Error::NothingToStart)
            }
        }
        LaunchDetect::ForgeLike => match arg_files(dir)? {
            Some(files) => Ok(LaunchSpec::ArgFiles { files }),
            None => forge_jar(dir),
        },
    }
}

/// The argument files the last `java` command of `run.bat` names, if any.
fn arg_files(dir: &Path) -> Result<Option<Vec<String>>> {
    let script = dir.join("run.bat");
    let text = match std::fs::read(&script) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(file_error(&script, source)),
    };
    let text = String::from_utf8_lossy(&text);
    script_args(&text)
        .map(|files| {
            files
                .into_iter()
                .map(|file| inside(dir, file, "run.bat"))
                .collect()
        })
        .transpose()
}

/// What the last `java` command of a script names as files of arguments.
pub(crate) fn script_args(text: &str) -> Option<Vec<&str>> {
    text.lines()
        .filter(|line| line.trim_start().starts_with("java "))
        .map(|line| {
            line.split_whitespace()
                .filter_map(|word| word.strip_prefix('@'))
                .collect::<Vec<_>>()
        })
        .rfind(|files| !files.is_empty())
}

/// The jar older versions of Forge are started from.
fn forge_jar(dir: &Path) -> Result<LaunchSpec> {
    let entries = std::fs::read_dir(dir).map_err(|source| file_error(dir, source))?;
    entries
        .flatten()
        // Not a link: this is the entry's own type.
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| {
            name.starts_with("forge-")
                && name.ends_with(".jar")
                && !name.ends_with("-installer.jar")
                && !name.ends_with("-shim.jar")
        })
        .min()
        .map(|file| LaunchSpec::Jar { file })
        .ok_or(Error::NothingToStart)
}

/// Checks how a relative path from outside is written, and returns it with `/` in
/// it. `source` is where it was read.
pub(crate) fn relative(path: &str, source: &str) -> Result<String> {
    let parts: Vec<&str> = path.split(['/', '\\']).collect();
    if parts.iter().all(|part| is_file_name(part)) {
        Ok(parts.join("/"))
    } else {
        Err(bad_answer(source, format!("unusable path {path:?}")))
    }
}

/// `relative` for a path in `dir`, which must not lead out of it through a link
/// either.
pub(crate) fn inside(dir: &Path, path: &str, source: &str) -> Result<String> {
    let relative = relative(path, source)?;
    // One that is missing leads nowhere. Both are compared as Windows spells them:
    // `simplified` leaves the longer one its prefix when the shorter loses it.
    if let Ok(full) = std::fs::canonicalize(dir.join(path)) {
        let root = std::fs::canonicalize(dir).map_err(|source| file_error(dir, source))?;
        if !full.starts_with(root) {
            return Err(bad_answer(source, format!("unusable path {path:?}")));
        }
    }
    Ok(relative)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use async_trait::async_trait;
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::cores::is_core;
    use crate::http::{Artifact, Fetch};
    use crate::provider::{Build, GameVersion};
    use crate::run::{DEFAULT_PORT, listed_port};

    #[test]
    fn the_port_is_written_unless_the_settings_name_it_already() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.properties");
        // The usual one is what a server takes without being told.
        write_port(dir.path(), DEFAULT_PORT).unwrap();
        assert!(!file.exists());

        let theirs = "# as it came\nserver-port=25570\n";
        std::fs::write(&file, theirs).unwrap();
        write_port(dir.path(), 25570).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), theirs);
        // Settings that name another port do not keep it because the usual one
        // was chosen.
        write_port(dir.path(), DEFAULT_PORT).unwrap();
        assert_eq!(listed_port(dir.path()), DEFAULT_PORT);
    }

    /// Read, they could name another port than the one that was taken for it.
    #[test]
    fn settings_that_cannot_be_read_do_not_pass_for_the_usual_port() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.properties");
        std::fs::write(&file, "server-port=25570\n").unwrap();
        let held = std::os::windows::fs::OpenOptionsExt::share_mode(
            std::fs::OpenOptions::new().read(true),
            0,
        )
        .open(&file)
        .unwrap();

        let written = write_port(dir.path(), DEFAULT_PORT);

        assert!(written.is_err(), "{written:?}");
        drop(held);
    }

    /// Offers this one plan.
    struct Planned(InstallPlan);

    #[async_trait]
    impl Provider for Planned {
        async fn versions(&self, _: &dyn Fetch) -> Result<Vec<GameVersion>> {
            Ok(Vec::new())
        }

        async fn builds(&self, _: &dyn Fetch, _: &str) -> Result<Vec<Build>> {
            Ok(Vec::new())
        }

        async fn plan(&self, _: &dyn Fetch, _: &str, _: &str) -> Result<InstallPlan> {
            Ok(self.0.clone())
        }
    }

    /// Stops pretending also when the test fails.
    struct Unsure;

    impl Drop for Unsure {
        fn drop(&mut self) {
            crate::job::UNSURE.set(false);
        }
    }

    #[tokio::test]
    async fn what_may_still_run_keeps_its_folders() {
        let dir = tempfile::tempdir().unwrap();
        // In place of Java: does what the lines of the jar say.
        let fake = tool::fake_tool(dir.path());
        let server = MockServer::start().await;
        let installer = |orders: &str| Method::Installer {
            args: vec![orders.to_string()],
            launch: LaunchDetect::Jar("run.jar".to_string()),
        };
        let build_tools = Method::BuildTools {
            rev: "1.20.1".to_string(),
            sha256: None,
        };
        // The method, what the jar says, the exit code an error names, and how
        // many folders stay.
        let cases = [
            (installer("exit=1"), "", Some(1), 1),
            (installer("write=run.jar"), "", None, 1),
            // Run for its list of settings.
            (Method::RunJar, "", None, 1),
            (build_tools.clone(), "exit=1", Some(1), 2),
            (build_tools, "result=spigot-1.20.1.jar", None, 2),
        ];
        for (number, (method, jar, code, folders)) in cases.into_iter().enumerate() {
            let home = dir.path().join(number.to_string());
            let paths = Paths::with_roots(&home.join("home"), &home.join("local"));
            for java in ["adoptium-8-jre", "adoptium-8-jdk"] {
                let bin = paths.java.join(java).join("bin");
                std::fs::create_dir_all(&bin).unwrap();
                std::fs::copy(&fake, bin.join("java.exe")).unwrap();
            }
            let at = format!("/{number}.jar");
            Mock::given(path(at.as_str()))
                .respond_with(ResponseTemplate::new(200).set_body_string(jar))
                .mount(&server)
                .await;
            let tools = Tools {
                providers: Arc::new(crate::provider::provider),
                init_limits: InitLimits::default(),
                http: Arc::new(
                    Http::new(&paths)
                        .unwrap()
                        .with_retry_delays([Duration::ZERO; 3]),
                ),
                store: Arc::new(Store::open(&paths).unwrap()),
                java: Arc::new(
                    JavaStore::new(&paths)
                        .with_sources(&format!("{}/all.json", server.uri()), &server.uri()),
                ),
                plans: Arc::new(PlanStore::open(&paths)),
                cores: Cores::open(&paths),
                paths: paths.clone(),
            };
            let req = InstallRequest {
                name: "a".to_string(),
                kind: ServerKind::Paper,
                loader: None,
                game: "1.20.1".to_string(),
                build: Some("1".to_string()),
                memory_mb: 1024,
                java: JavaChoice::Auto,
                parent_dir: None,
                eula_accepted: true,
            };
            let plan = InstallPlan {
                java_major: 8,
                artifact: Artifact {
                    url: format!("{}{at}", server.uri()),
                    file_name: "server.jar".to_string(),
                    hash: None,
                    size: None,
                },
                method,
            };
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            crate::job::UNSURE.set(true);
            let unsure = Unsure;

            let result =
                install_from(&tools, &Planned(plan), req, tx, CancellationToken::new()).await;

            drop(unsure);
            match (code, result) {
                (Some(code), Err(Error::InstallerFailed { code: found, .. })) => {
                    assert_eq!(found, code, "{number}: the first error");
                }
                (None, Err(Error::StillRunning)) => {}
                (_, result) => panic!("{number}: {result:?}"),
            }
            let kept: Vec<serde_json::Value> =
                serde_json::from_slice(&std::fs::read(paths.state.join(journal::RECORD)).unwrap())
                    .unwrap();
            assert_eq!(kept.len(), folders, "{number}: {kept:?}");
            let kept: Vec<PathBuf> = kept
                .iter()
                .map(|entry| PathBuf::from(entry["dir"].as_str().unwrap()))
                .collect();
            assert!(kept.iter().all(|dir| dir.is_dir()), "{number}: {kept:?}");
            assert_eq!(tools.store.servers(), []);

            // The next start.
            clean_leftovers(&paths);
            assert!(kept.iter().all(|dir| !dir.exists()), "{number}: {kept:?}");
        }
    }

    /// What changing the core of a server does with this: it has no server to
    /// make, only a folder to put the core into.
    #[tokio::test]
    async fn a_core_is_had_in_a_folder_without_settings_of_a_server_or_an_eula() {
        let dir = tempfile::tempdir().unwrap();
        let fake = tool::fake_tool(dir.path());
        let server = MockServer::start().await;
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let bin = paths.java.join("adoptium-8-jre").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::copy(&fake, bin.join("java.exe")).unwrap();
        // A list of its settings long enough to be its own.
        let jar = "write=server.properties:a=1|b=1|c=1|d=1|e=1|f=1|g=1|h=1|i=1|j=1|k=1";
        Mock::given(path("/a.jar"))
            .respond_with(ResponseTemplate::new(200).set_body_string(jar))
            .expect(1)
            .mount(&server)
            .await;
        let tools = Tools {
            providers: Arc::new(crate::provider::provider),
            init_limits: InitLimits::default(),
            http: Arc::new(Http::new(&paths).unwrap()),
            store: Arc::new(Store::open(&paths).unwrap()),
            java: Arc::new(JavaStore::new(&paths)),
            plans: Arc::new(PlanStore::open(&paths)),
            cores: Cores::open(&paths),
            paths: paths.clone(),
        };
        let provider = Planned(InstallPlan {
            java_major: 8,
            artifact: Artifact {
                url: format!("{}/a.jar", server.uri()),
                file_name: "server.jar".to_string(),
                hash: None,
                size: Some(jar.len() as u64),
            },
            method: Method::RunJar,
        });
        let want = CoreWant {
            kind: ServerKind::Paper,
            loader: None,
            game: "1.20.1".to_string(),
            build: Some("1".to_string()),
            java: JavaChoice::Vendor(JavaVendor::Adoptium),
        };
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let cancel = CancellationToken::new();

        // Downloaded the first time, copied the second.
        for _ in 0..2 {
            let parent = tools.store.settings().servers_dir;
            let stage = Stage::new(&tools.paths, &tools.store, &parent).unwrap();

            let ready = core_into(&tools, &provider, &want, &stage, &tx, &cancel)
                .await
                .unwrap();

            assert_eq!((ready.build.as_str(), ready.java_major), ("1", 8));
            assert_eq!(ready.java, bin.join("java.exe"));
            let file = "server.jar".to_string();
            assert_eq!(ready.launch, LaunchSpec::Jar { file: file.clone() });
            let files: Vec<&str> = ready.list.files.iter().map(|f| f.path.as_str()).collect();
            assert_eq!(files, [file]);
            assert!(stage.dir().join("server.jar").is_file());
            for left in ["eula.txt", "server.json"] {
                assert!(!stage.dir().join(left).exists(), "{left}");
            }
            stage.discard().await;
        }
    }

    #[test]
    fn the_note_of_a_core_is_read_back_and_never_leaves_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let list = CoreList {
            key: CoreKey {
                kind: ServerKind::Paper,
                loader: None,
                game: "1.20.1".to_string(),
                build: "1".to_string(),
            },
            files: vec![cores::CoreFile {
                path: "server.jar".to_string(),
                size: 1,
                sha256: [7; 32],
            }],
            launch: LaunchSpec::Jar {
                file: "server.jar".to_string(),
            },
            java_major: 8,
            published: None,
        };
        assert_eq!(noted_core(&state, "a"), None);

        note_core(&state, "a", &list).unwrap();

        assert_eq!(noted_core(&state, "a"), Some(list.clone()));
        // An id is read from a file that anyone can write.
        for id in ["../a", "a/b", r"..\a", ""] {
            let noted = note_core(&state, id, &list);
            assert!(matches!(noted, Err(Error::BadName(_))), "{id}: {noted:?}");
            assert_eq!(noted_core(&state, id), None, "{id}");
        }
        assert!(!state.join("a.json").exists());
        // Nor is a note believed that names what is no part of a core.
        let mut stray = list.clone();
        stray.files[0].path = "../server.jar".to_string();
        note_core(&state, "b", &stray).unwrap();
        assert_eq!(noted_core(&state, "b"), None);

        forget_core(&state, "a").unwrap();
        assert_eq!(noted_core(&state, "a"), None);
        forget_core(&state, "a").unwrap();
    }

    /// Which places of a new server's folder each kind fills, to decide
    /// `is_core` by:
    ///
    ///     cargo test -p mcsm-core --lib where_the_cores_of_the_nine_kinds_are -- --ignored --nocapture
    ///
    /// Downloads the newest server of every kind and its Java into a temporary
    /// folder, sets each up as an install does and has it list its settings, which
    /// unpacks what it unpacks. It stops before `eula.txt` is written, so no
    /// server makes a world. BuildTools also writes to `.m2` in the user's folder.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "downloads every kind of server"]
    async fn where_the_cores_of_the_nine_kinds_are() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let tools = Tools {
            providers: Arc::new(crate::provider::provider),
            init_limits: InitLimits::default(),
            http: Arc::new(Http::new(&paths).unwrap()),
            store: Arc::new(Store::open(&paths).unwrap()),
            java: Arc::new(JavaStore::new(&paths)),
            plans: Arc::new(PlanStore::open(&paths)),
            cores: Cores::open(&paths),
            paths,
        };
        let kinds = [
            (ServerKind::Vanilla, None),
            (ServerKind::Fabric, None),
            (ServerKind::Forge, None),
            (ServerKind::NeoForge, None),
            (ServerKind::Quilt, None),
            (ServerKind::Paper, None),
            (ServerKind::Spigot, None),
            (ServerKind::Purpur, None),
            (ServerKind::Arclight, Some(ArclightLoader::Forge)),
            (ServerKind::Arclight, Some(ArclightLoader::NeoForge)),
            (ServerKind::Arclight, Some(ArclightLoader::Fabric)),
        ];
        let mut failed = Vec::new();
        for (kind, loader) in kinds {
            if let Err(error) = show_places(&tools, kind, loader).await {
                println!("{kind:?} {loader:?}: FAILED {error:?}");
                failed.push((kind, loader));
            }
        }
        assert!(failed.is_empty(), "{failed:?}");
    }

    async fn show_places(
        tools: &Tools,
        kind: ServerKind,
        loader: Option<ArclightLoader>,
    ) -> Result<()> {
        let p = provider(kind, loader);
        let http = tools.http.as_ref();
        let mut newest = None;
        for version in p.versions(http).await? {
            if version.stable && p.builds(http, &version.id).await.is_ok() {
                newest = Some(version.id);
                break;
            }
        }
        let game = newest.ok_or_else(|| Error::NoBuild(format!("{kind:?}")))?;
        let want = CoreWant {
            kind,
            loader,
            game: game.clone(),
            build: None,
            java: JavaChoice::Auto,
        };
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let making = Making {
            tools,
            want: &want,
            tx: &tx,
            cancel: &cancel,
        };
        let parent = tools.store.settings().servers_dir;
        let stage = Stage::new(&tools.paths, &tools.store, &parent)?;
        let (build, plan) = making.order(p.as_ref()).await?;
        let java = making
            .download(plan.java_major, None, Some(&plan), stage.dir())
            .await?;
        let launch = making.set_up(&plan, &java.setup, &stage).await?;
        let config = making.config(build.clone(), plan.java_major, launch.clone());
        let (source, _) = making.list_settings(&config, &java.server, &stage).await?;
        println!("{kind:?} {loader:?} {game} build {build}, settings {source:?}, {launch:?}");

        // By the first name below the folder: files and bytes, kept and not.
        let mut places = std::collections::BTreeMap::<String, [u64; 4]>::new();
        let mut left = vec![(stage.dir().to_path_buf(), String::new())];
        while let Some((folder, above)) = left.pop() {
            let unreadable = |source| file_error(&folder, source);
            for entry in std::fs::read_dir(&folder).map_err(unreadable)? {
                let entry = entry.map_err(unreadable)?;
                let path = format!("{above}{}", entry.file_name().to_string_lossy());
                let meta = entry.metadata().map_err(unreadable)?;
                if meta.is_dir() {
                    left.push((entry.path(), format!("{path}/")));
                    continue;
                }
                let place = match path.split_once('/') {
                    Some((top, _)) => format!("{top}/"),
                    None => path.clone(),
                };
                let counts = places.entry(place).or_default();
                let at = if is_core(kind, &path) { 0 } else { 2 };
                counts[at] += 1;
                counts[at + 1] += meta.len();
            }
        }
        let mb = |bytes: u64| bytes as f64 / f64::from(1 << 20);
        for (place, [kept, kept_bytes, other, other_bytes]) in places {
            println!(
                "    {place:32} kept {kept:4} files {:7.1} MB, left {other:4} files {:7.1} MB",
                mb(kept_bytes),
                mb(other_bytes)
            );
        }
        stage.discard().await;
        Ok(())
    }

    #[tokio::test]
    async fn a_new_server_says_that_rights_are_needed_before_anything_is_fetched() {
        let dir = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        let mut paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let drive = crate::rights::testing::stand_in(dir.path(), &mut paths);
        let tools = Tools {
            providers: Arc::new(crate::provider::provider),
            init_limits: InitLimits::default(),
            http: Arc::new(Http::new(&paths).unwrap()),
            store: Arc::new(Store::open(&paths).unwrap()),
            java: Arc::new(JavaStore::new(&paths)),
            plans: Arc::new(PlanStore::open(&paths)),
            cores: Cores::open(&paths),
            paths: paths.clone(),
        };
        let provider = Planned(InstallPlan {
            java_major: 8,
            artifact: Artifact {
                url: format!("{}/a.jar", server.uri()),
                file_name: "server.jar".to_string(),
                hash: None,
                size: Some(1),
            },
            method: Method::RunJar,
        });
        let parent = drive.join("servers");
        let req = InstallRequest {
            name: "a".to_string(),
            kind: ServerKind::Paper,
            loader: None,
            game: "1.20.1".to_string(),
            build: Some("1".to_string()),
            memory_mb: 1024,
            java: JavaChoice::Vendor(JavaVendor::Adoptium),
            parent_dir: Some(parent.clone()),
            eula_accepted: true,
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let _locked = crate::rights::testing::Locked::new(&drive);

        let told = install_from(&tools, &provider, req, tx, CancellationToken::new()).await;

        assert!(
            matches!(&told, Err(Error::NeedsRights { folder, .. }) if *folder == parent),
            "{told:?}"
        );
        assert_eq!(rx.try_recv().ok(), None);
        assert!(server.received_requests().await.unwrap().is_empty());
    }
}
