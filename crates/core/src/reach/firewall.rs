//! Whether the firewall of Windows lets friends in to a server, and the rules
//! that let them.
//!
//! Anyone can read the rules, but only an administrator can change them. For
//! that the app starts itself once more with [`ALLOW`] or [`ALLOW_OVER_BLOCK`],
//! Windows asks the user, and [`answer`] does the one thing and ends. Any other
//! program of the user can start it so too. What it is given is therefore
//! checked there again as if it came from a stranger, and the worst it can do is
//! to let a file named `java.exe` on a drive of this PC be reached at some ports.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf, Prefix};

use windows::Win32::Foundation::VARIANT_TRUE;
use windows::Win32::NetworkManagement::WindowsFirewall::{
    INetFwPolicy2, INetFwRule, INetFwRule3, INetFwRules, NET_FW_ACTION_ALLOW, NET_FW_ACTION_BLOCK,
    NET_FW_MODIFY_STATE_INBOUND_BLOCKED, NET_FW_MODIFY_STATE_OK, NET_FW_PROFILE_TYPE2,
    NET_FW_PROFILE2_DOMAIN, NET_FW_PROFILE2_PRIVATE, NET_FW_PROFILE2_PUBLIC, NET_FW_RULE_DIR_IN,
    NetFwPolicy2, NetFwRule,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Ole::IEnumVARIANT;
use windows::Win32::System::Variant::{VARIANT, VT_DISPATCH};
use windows::core::{BSTR, Interface};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_CANCELLED, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS,
    GetLastError, WAIT_OBJECT_0,
};
use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
use windows_sys::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, RegCloseKey, RegOpenKeyExW, RegQueryInfoKeyW,
};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE};
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

use crate::files::handles::open_held;
use crate::paths::simplified;
use crate::reach::{Port, PortKey, Proto};
use crate::{Error, Result};

/// What the app is started with to put rules in: this, the path of the
/// `java.exe`, and the ports as `tcp:25565`. Nothing else is taken.
const ALLOW: &str = "--allow-in-firewall";
/// The same, and the user agreed to rules being taken away that block this
/// `java.exe`.
const ALLOW_OVER_BLOCK: &str = "--allow-in-firewall-over-block";
/// More ports than any server has.
const MAX_PORTS: usize = 100;
/// How long the run with administrator rights may take once the user has agreed.
/// It takes a second or two.
const RUN_LIMIT_MS: u32 = 60_000;

/// `NET_FW_IP_PROTOCOL_*` of the rules that matter here.
const TCP: i32 = 6;
const UDP: i32 = 17;
const ANY_PROTOCOL: i32 = 256;

/// Where Windows keeps the rules that a company or a school has put in, by group
/// policy and by its device management. The list of rules may leave them out.
const COMPANY_RULES: &[&str] = &[
    r"SOFTWARE\Policies\Microsoft\WindowsFirewall\FirewallRules",
    r"SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy\Mdm\FirewallRules",
];

/// What the firewall of Windows does with friends who want in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wall {
    Open,
    Blocked {
        /// A rule blocks just this `java.exe`, as Windows makes one when its
        /// question at the first start is cancelled. It has to go for friends to
        /// come in, which the user is asked about first.
        by_rule: bool,
    },
    /// It cannot be told.
    Unknown,
}

/// Why no rules were put in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotAllowed {
    /// A company or a school decides about the firewall of this PC.
    Managed,
    /// The firewall is set to let nobody in, whatever the rules say.
    AllBlocked,
    /// A rule that is not about this `java.exe` alone blocks a port. It is not
    /// the app's to take away.
    OtherRule,
    /// A rule blocks this `java.exe`, and taking it away was not asked for.
    ThisJava,
    /// The `java.exe` is where no rule can be made for it: not on a drive of this
    /// PC, or in a folder with a `%` in its name, which a rule reads otherwise.
    JavaPlace,
    /// Windows refused, or did not answer.
    Failed,
}

impl NotAllowed {
    const ALL: [NotAllowed; 6] = [
        NotAllowed::Managed,
        NotAllowed::AllBlocked,
        NotAllowed::OtherRule,
        NotAllowed::ThisJava,
        NotAllowed::JavaPlace,
        NotAllowed::Failed,
    ];

    /// What the run with administrator rights ends with. Apart from 1 and 101,
    /// with which a program ends that broke.
    fn code(self) -> i32 {
        match self {
            NotAllowed::Managed => 10,
            NotAllowed::AllBlocked => 11,
            NotAllowed::OtherRule => 12,
            NotAllowed::ThisJava => 13,
            NotAllowed::JavaPlace => 14,
            NotAllowed::Failed => 15,
        }
    }

    fn of_code(code: i32) -> NotAllowed {
        let known = NotAllowed::ALL.into_iter().find(|why| why.code() == code);
        known.unwrap_or(NotAllowed::Failed)
    }
}

/// Whether friends get through the firewall of Windows to the ports of `ports`
/// that are to be open, on the kinds of network that are on now. Needs no rights.
/// Not for the thread that draws: it reads some hundred rules.
pub fn look(java: &Path, ports: &[Port]) -> Wall {
    let Ok(java) = resolved(java) else {
        return Wall::Unknown;
    };
    let policy = with_com(|| read(&java, true).map(|firewall| firewall.policy));
    policy.map_or(Wall::Unknown, |policy| reckon(&policy, &keys(ports)))
}

/// Lets this `java.exe` be reached at the ports of `ports` that are to be open.
/// Windows asks the user for administrator rights, unless all is in place
/// already, and this waits for the end of it: not for the thread that draws.
///
/// A rule that blocks this `java.exe` goes only with `over_block`, which the user
/// is asked about first. Without it such a rule is [`NotAllowed::ThisJava`].
/// `Error::Cancelled` if the user said no to Windows.
pub fn allow(java: &Path, ports: &[Port], over_block: bool) -> Result<()> {
    let place = || Error::Firewall(NotAllowed::JavaPlace);
    let java = resolved(java).map_err(|_| place())?;
    let ports = keys(ports);
    if ports.is_empty() {
        return Ok(());
    }
    if ports.len() > MAX_PORTS {
        return Err(Error::Firewall(NotAllowed::Failed));
    }
    // All of this is looked at again with administrator rights. Here it saves the
    // user a question of Windows that would lead nowhere.
    let java_file = java.to_str().ok_or_else(place)?;
    hold_java(&java).ok_or_else(place)?;
    let steps = with_com(|| {
        let firewall = read(&java, false).map_err(|_| NotAllowed::Failed)?;
        plan(&firewall.policy, &ports, over_block)
    })
    .map_err(Error::Firewall)?;
    if steps.is_empty() {
        return Ok(());
    }
    run_as_admin(&command_line(java_file, &ports, over_block))
}

/// The exit code, if the app was started to put rules in. Asked before anything
/// else of the app begins: it opens no window, no settings and no log.
pub fn answer(args: impl Iterator<Item = OsString>) -> Option<i32> {
    answer_with(args, put_in)
}

fn answer_with(
    args: impl Iterator<Item = OsString>,
    work: impl FnOnce(&Path, &[PortKey], bool) -> Result<(), NotAllowed>,
) -> Option<i32> {
    let args: Vec<OsString> = args.collect();
    let (first, rest) = args.split_first()?;
    let over_block = match first.to_str() {
        Some(ALLOW) => false,
        Some(ALLOW_OVER_BLOCK) => true,
        _ => return None,
    };
    let done = match asked(rest) {
        Some((java, ports)) => work(&java, &ports, over_block),
        None => Err(NotAllowed::Failed),
    };
    Some(done.map_or_else(NotAllowed::code, |()| 0))
}

/// What is asked for, if every part of it is as it should be.
fn asked(args: &[OsString]) -> Option<(PathBuf, Vec<PortKey>)> {
    let (java, ports) = args.split_first()?;
    let java = PathBuf::from(java);
    if !is_java_path(&java) || ports.is_empty() || ports.len() > MAX_PORTS {
        return None;
    }
    let mut keys = Vec::with_capacity(ports.len());
    for port in ports {
        let key = port_of(port.to_str()?)?;
        if keys.contains(&key) {
            return None;
        }
        keys.push(key);
    }
    Some((java, keys))
}

/// A port as [`port_text`] writes it, and in no other spelling.
fn port_of(text: &str) -> Option<PortKey> {
    let (proto, number) = text.split_once(':')?;
    let key = PortKey {
        number: number.parse().ok().filter(|number| *number > 0)?,
        proto: match proto {
            "tcp" => Proto::Tcp,
            "udp" => Proto::Udp,
            _ => return None,
        },
    };
    (port_text(key) == text).then_some(key)
}

fn port_text(key: PortKey) -> String {
    let proto = match key.proto {
        Proto::Tcp => "tcp",
        Proto::Udp => "udp",
    };
    format!("{proto}:{}", key.number)
}

/// What follows the name of the program. Between quotes only a quote and the
/// backslashes before one mean something else than themselves, and the path has
/// passed [`is_java_path`]: it holds no quote and ends in `java.exe`.
fn command_line(java: &str, ports: &[PortKey], over_block: bool) -> String {
    let word = if over_block { ALLOW_OVER_BLOCK } else { ALLOW };
    let mut line = format!("{word} \"{java}\"");
    for port in ports {
        line.push(' ');
        line.push_str(&port_text(*port));
    }
    line
}

/// Whether this is the full path of a `java.exe` on a drive with a letter, spelled
/// in the one plain way, which a rule reads as it stands.
fn is_java_path(path: &Path) -> bool {
    let Some(text) = path.to_str() else {
        return false;
    };
    let mut parts = path.components();
    let on_drive = matches!(
        parts.next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_))
    );
    on_drive
        && parts.next() == Some(Component::RootDir)
        && parts.all(|part| matches!(part, Component::Normal(_)))
        && text.get(2..3) == Some("\\")
        && is_java(text)
        && text.get(3..).is_some_and(|names| {
            names.split('\\').all(|name| {
                // `%` is where a rule puts in a variable, `:` leads into a stream.
                !name.is_empty()
                    && !name.ends_with(['.', ' '])
                    && !name.contains(['%', ':', '"', '/', '<', '>', '|', '?', '*'])
                    && !name.chars().any(char::is_control)
            })
        })
}

/// Whether the last name in `path` is `java.exe`.
fn is_java(path: &str) -> bool {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    name.eq_ignore_ascii_case("java.exe")
}

/// Whether `path`, which begins with a letter and a colon, is on a drive of this
/// PC and not on one of the network.
fn on_local_drive(path: &str) -> bool {
    let Some(drive) = path.get(..2) else {
        return false;
    };
    let root = wide(OsStr::new(&format!("{drive}\\")));
    // SAFETY: the string ends in a zero and outlives the call.
    matches!(
        unsafe { GetDriveTypeW(root.as_ptr()) },
        DRIVE_FIXED | DRIVE_REMOVABLE
    )
}

/// Holds the `java.exe` at `path` and every folder above it, so that it stays what
/// was checked until the rule is made. `None` if it is no file on a drive of this
/// PC, if there is a link on the way, or if it has another name than this.
fn hold_java(path: &Path) -> Option<Vec<File>> {
    if !is_java_path(path) || !on_local_drive(path.to_str()?) {
        return None;
    }
    let mut above: Vec<&Path> = path
        .ancestors()
        .skip(1)
        .filter(|part| part.file_name().is_some())
        .collect();
    // From the drive down: nothing is opened below a folder that is not held yet,
    // or a link put there could lead this run to another PC.
    above.reverse();
    let mut held = Vec::with_capacity(above.len() + 1);
    for folder in above {
        let (file, meta) = open_held(folder).ok()?;
        if !meta.is_dir() {
            return None;
        }
        held.push(file);
    }
    let (file, meta) = open_held(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    held.push(file);
    // Short names and another case are other spellings of it.
    (resolved(path).ok()? == path).then_some(held)
}

/// The path Windows itself has for the `java.exe`, which a rule has to name.
fn resolved(java: &Path) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(java).map(simplified)
}

/// The ports that are to be open, each once.
fn keys(ports: &[Port]) -> Vec<PortKey> {
    let mut keys = Vec::new();
    for port in ports.iter().filter(|port| port.open) {
        let key = PortKey {
            number: port.number,
            proto: port.proto,
        };
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

/// What of the firewall counts for a server.
struct Policy {
    /// The kinds of network that are on now.
    profiles: Vec<Profile>,
    changes: Changes,
    /// There are rules of a company, which may not be in `rules`.
    company_rules: bool,
    /// The rules for what comes in that are on.
    rules: Vec<Rule>,
}

#[derive(Clone, Copy)]
struct Profile {
    bit: i32,
    on: bool,
    /// Lets nobody in, whatever the rules say.
    blocks_all: bool,
    /// Lets everybody in whom no rule blocks.
    lets_by_default: bool,
}

/// Whether rules that are put in count.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Changes {
    Count,
    AllBlocked,
    Managed,
}

struct Rule {
    app: App,
    blocks: bool,
    /// `None` for both.
    proto: Option<Proto>,
    ports: Ports,
    profiles: i32,
    scope: Scope,
}

/// Which program a rule is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum App {
    Any,
    This,
    /// Maybe this one, by another spelling of its path.
    Unsure,
    Other,
}

/// For whom a rule holds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Everyone,
    /// Only some addresses, network cards or users.
    Some,
    /// A service of Windows or an app of its store, which a server is not.
    NoServer,
}

struct Ports {
    /// First and last of each range.
    ranges: Vec<(u16, u16)>,
    /// There is also something by name, such as `RPC`, or something unknown.
    more: bool,
}

/// Whether a rule holds for a port.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    No,
    Maybe,
    Yes,
}

/// The local ports of a rule as Windows writes them: `25565,30000-30010`.
fn ports_of(text: &str) -> Ports {
    let mut ports = Ports {
        ranges: Vec::new(),
        more: false,
    };
    if text.trim().is_empty() {
        ports.ranges.push((0, u16::MAX));
    }
    let parts = text.split(',').map(str::trim);
    for part in parts.filter(|part| !part.is_empty()) {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        match (first.trim().parse(), last.trim().parse()) {
            _ if part == "*" => ports.ranges.push((0, u16::MAX)),
            (Ok(first), Ok(last)) => ports.ranges.push((first, last)),
            _ => ports.more = true,
        }
    }
    ports
}

impl Rule {
    /// Leaves out which program it is for.
    fn hits(&self, port: PortKey, profile: i32) -> Hit {
        let within = |(first, last): &(u16, u16)| (*first..=*last).contains(&port.number);
        let of_proto = self.proto.is_none_or(|proto| proto == port.proto);
        if self.profiles & profile == 0 || !of_proto || self.scope == Scope::NoServer {
            return Hit::No;
        }
        match (self.ports.ranges.iter().any(within), self.scope) {
            (true, Scope::Everyone) => Hit::Yes,
            (true, _) => Hit::Maybe,
            (false, _) if self.ports.more => Hit::Maybe,
            (false, _) => Hit::No,
        }
    }

    /// Whether it surely lets this `java.exe` be reached there by everyone.
    fn lets_in(&self, port: PortKey, profile: i32) -> bool {
        !self.blocks
            && matches!(self.app, App::Any | App::This)
            && self.hits(port, profile) == Hit::Yes
    }
}

/// What the rules come to for these ports. The worst of all ports and kinds of
/// network counts, and what cannot be told is never open.
fn reckon(policy: &Policy, ports: &[PortKey]) -> Wall {
    if policy.profiles.is_empty() || policy.changes == Changes::Managed {
        return Wall::Unknown;
    }
    let mut worst = Wall::Open;
    for profile in policy.profiles.iter().filter(|profile| profile.on) {
        for port in ports {
            let here = reckon_one(policy, *profile, *port);
            let rank = |wall| match wall {
                Wall::Open => 0,
                Wall::Unknown => 1,
                Wall::Blocked { by_rule } => 2 + i32::from(by_rule),
            };
            if rank(here) > rank(worst) {
                worst = here;
            }
        }
    }
    worst
}

fn reckon_one(policy: &Policy, profile: Profile, port: PortKey) -> Wall {
    if profile.blocks_all || policy.changes == Changes::AllBlocked {
        return Wall::Blocked { by_rule: false };
    }
    // What blocks goes before what lets in.
    let mut blocked = false;
    let mut unsure = policy.company_rules;
    for rule in policy.rules.iter().filter(|rule| rule.blocks) {
        match (rule.hits(port, profile.bit), rule.app) {
            (Hit::No, _) | (_, App::Other) => {}
            (Hit::Yes, App::This) => return Wall::Blocked { by_rule: true },
            (Hit::Yes, App::Any) => blocked = true,
            (Hit::Maybe, _) | (Hit::Yes, App::Unsure) => unsure = true,
        }
    }
    if blocked {
        return Wall::Blocked { by_rule: false };
    }
    if unsure {
        return Wall::Unknown;
    }
    let mut rules = policy.rules.iter();
    if profile.lets_by_default || rules.any(|rule| rule.lets_in(port, profile.bit)) {
        return Wall::Open;
    }
    let maybe = policy.rules.iter().any(|rule| {
        !rule.blocks && rule.app == App::Unsure && rule.hits(port, profile.bit) == Hit::Yes
    });
    if maybe {
        Wall::Unknown
    } else {
        Wall::Blocked { by_rule: false }
    }
}

/// What has to be done for the ports to be let in.
#[derive(Debug, PartialEq, Eq)]
struct Steps {
    add: Vec<PortKey>,
    /// Which of the rules go.
    remove: Vec<usize>,
}

impl Steps {
    fn is_empty(&self) -> bool {
        self.add.is_empty() && self.remove.is_empty()
    }
}

/// Only rules for exactly this `java.exe` that surely block one of the ports now
/// are ever among those to go.
fn plan(
    policy: &Policy,
    ports: &[PortKey],
    over_block: bool,
) -> std::result::Result<Steps, NotAllowed> {
    let blocks_all = policy.profiles.iter().any(|profile| profile.blocks_all);
    match policy.changes {
        Changes::Managed => return Err(NotAllowed::Managed),
        Changes::AllBlocked => return Err(NotAllowed::AllBlocked),
        Changes::Count if blocks_all => return Err(NotAllowed::AllBlocked),
        Changes::Count if policy.profiles.is_empty() => return Err(NotAllowed::Failed),
        Changes::Count => {}
    }
    let in_the_way = |rule: &Rule| {
        rule.blocks
            && ports.iter().any(|port| {
                let mut profiles = policy.profiles.iter();
                profiles.any(|profile| rule.hits(*port, profile.bit) == Hit::Yes)
            })
    };
    let mut remove = Vec::new();
    for (at, rule) in policy.rules.iter().enumerate() {
        match rule.app {
            App::Any if in_the_way(rule) => return Err(NotAllowed::OtherRule),
            App::This if in_the_way(rule) => remove.push(at),
            _ => {}
        }
    }
    if !remove.is_empty() && !over_block {
        return Err(NotAllowed::ThisJava);
    }
    let let_in = |port: PortKey| {
        policy.profiles.iter().all(|profile| {
            let mut rules = policy.rules.iter();
            rules.any(|rule| rule.lets_in(port, profile.bit))
        })
    };
    let add = ports.iter().copied().filter(|port| !let_in(*port));
    Ok(Steps {
        add: add.collect(),
        remove,
    })
}

/// The firewall as it was read, with the rules themselves beside what
/// [`Policy::rules`] says of them.
struct Firewall {
    policy: Policy,
    rules: Vec<INetFwRule>,
    list: INetFwRules,
}

/// Runs `work` with COM, which is started and ended on this thread. What `work`
/// takes from COM must not outlive it.
fn with_com<T>(work: impl FnOnce() -> T) -> T {
    struct Com(bool);
    impl Drop for Com {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: ends the start below, on the same thread.
                unsafe { CoUninitialize() };
            }
        }
    }
    // SAFETY: takes flags only. A thread that has COM in another way keeps it, and
    // the firewall takes both.
    let started =
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let _com = Com(started.is_ok());
    work()
}

/// Reads the firewall for this `java.exe`. With `follow` a rule that names it by
/// another path is found out, for which files are opened: not with administrator
/// rights, as any folder in a rule can be a link by now.
fn read(java: &Path, follow: bool) -> windows::core::Result<Firewall> {
    // SAFETY: COM is on, see `with_com`. Every call here takes and gives values
    // that the crate owns and frees.
    unsafe {
        let firewall: INetFwPolicy2 = CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER)?;
        let now = firewall.CurrentProfileTypes()?;
        let mut profiles = Vec::new();
        for kind in [
            NET_FW_PROFILE2_DOMAIN,
            NET_FW_PROFILE2_PRIVATE,
            NET_FW_PROFILE2_PUBLIC,
        ] {
            if now & kind.0 != 0 {
                profiles.push(profile(&firewall, kind)?);
            }
        }
        let changes = match firewall.LocalPolicyModifyState()? {
            NET_FW_MODIFY_STATE_OK => Changes::Count,
            NET_FW_MODIFY_STATE_INBOUND_BLOCKED => Changes::AllBlocked,
            _ => Changes::Managed,
        };
        let list = firewall.Rules()?;
        let (mut known, mut rules) = (Vec::new(), Vec::new());
        let all: IEnumVARIANT = list._NewEnum()?.cast()?;
        loop {
            let mut next = [VARIANT::default()];
            let mut count = 0;
            all.Next(&mut next, &mut count).ok()?;
            if count == 0 {
                break;
            }
            let rule = rule_in(&next[0])?;
            if let Some(told) = rule_of(&rule, java, follow)? {
                known.push(told);
                rules.push(rule);
            }
        }
        Ok(Firewall {
            policy: Policy {
                profiles,
                changes,
                company_rules: has_company_rules(),
                rules: known,
            },
            rules,
            list,
        })
    }
}

/// # Safety
/// COM is on.
unsafe fn profile(
    firewall: &INetFwPolicy2,
    kind: NET_FW_PROFILE_TYPE2,
) -> windows::core::Result<Profile> {
    // SAFETY: as in `read`.
    unsafe {
        Ok(Profile {
            bit: kind.0,
            on: firewall.get_FirewallEnabled(kind)?.as_bool(),
            blocks_all: firewall.get_BlockAllInboundTraffic(kind)?.as_bool(),
            lets_by_default: firewall.get_DefaultInboundAction(kind)? == NET_FW_ACTION_ALLOW,
        })
    }
}

/// # Safety
/// COM is on.
unsafe fn rule_in(item: &VARIANT) -> windows::core::Result<INetFwRule> {
    let wrong = || windows::core::Error::from(windows::Win32::Foundation::E_UNEXPECTED);
    if item.vt() != VT_DISPATCH {
        return Err(wrong());
    }
    // SAFETY: its kind says that it holds this.
    let object = unsafe { &item.Anonymous.Anonymous.Anonymous.pdispVal };
    object.as_ref().ok_or_else(wrong)?.cast()
}

/// What counts of a rule, or `None` if it says nothing about a server: it is off,
/// or for what goes out, or for neither TCP nor UDP.
///
/// # Safety
/// COM is on.
unsafe fn rule_of(
    rule: &INetFwRule,
    java: &Path,
    follow: bool,
) -> windows::core::Result<Option<Rule>> {
    // SAFETY: as in `read`.
    unsafe {
        if rule.Direction()? != NET_FW_RULE_DIR_IN || !rule.Enabled()?.as_bool() {
            return Ok(None);
        }
        let proto = match rule.Protocol()? {
            TCP => Some(Proto::Tcp),
            UDP => Some(Proto::Udp),
            ANY_PROTOCOL => None,
            _ => return Ok(None),
        };
        Ok(Some(Rule {
            app: app_of(&rule.ApplicationName()?.to_string(), java, follow),
            blocks: rule.Action()? == NET_FW_ACTION_BLOCK,
            proto,
            // Without a protocol there are no ports either, which is all of them.
            ports: ports_of(&rule.LocalPorts()?.to_string()),
            profiles: rule.Profiles()?,
            scope: scope_of(rule)?,
        }))
    }
}

/// # Safety
/// COM is on.
unsafe fn scope_of(rule: &INetFwRule) -> windows::core::Result<Scope> {
    // SAFETY: as in `read`.
    unsafe {
        let more: INetFwRule3 = rule.cast()?;
        if !rule.ServiceName()?.is_empty() || !more.LocalAppPackageId()?.is_empty() {
            return Ok(Scope::NoServer);
        }
        let all = |text: BSTR| text.is_empty() || text == "*";
        let everyone = all(rule.RemoteAddresses()?)
            && all(rule.LocalAddresses()?)
            && all(rule.RemotePorts()?)
            && matches!(rule.InterfaceTypes()?.to_string().as_str(), "" | "All")
            && rule.Interfaces()?.is_empty()
            && more.SecureFlags()? == 0
            && more.LocalUserOwner()?.is_empty()
            && more.LocalUserAuthorizedList()?.is_empty()
            && more.RemoteUserAuthorizedList()?.is_empty()
            && more.RemoteMachineAuthorizedList()?.is_empty();
        Ok(if everyone {
            Scope::Everyone
        } else {
            Scope::Some
        })
    }
}

/// Which program a rule means by `name`.
fn app_of(name: &str, java: &Path, follow: bool) -> App {
    if name.is_empty() {
        return App::Any;
    }
    if java.to_str().is_some_and(|java| same_name(name, java)) {
        return App::This;
    }
    if !is_java(name) {
        return App::Other;
    }
    if !follow {
        return App::Unsure;
    }
    // A share is never opened: that would ask another PC.
    let on_drive = name.get(1..3) == Some(":\\") && !name.contains('%');
    if on_drive && on_local_drive(name) {
        match resolved(Path::new(name)) {
            Ok(real) if real == java => App::Unsure,
            _ => App::Other,
        }
    } else if name.starts_with(r"\\") && !name.starts_with(r"\\?\") {
        App::Other
    } else {
        App::Unsure
    }
}

/// Whether two paths are one to Windows, which does not tell `a` from `A`.
fn same_name(one: &str, other: &str) -> bool {
    let one: Vec<u16> = one.encode_utf16().collect();
    let other: Vec<u16> = other.encode_utf16().collect();
    // SAFETY: both have the length that is given and outlive the call.
    let told = unsafe {
        CompareStringOrdinal(
            one.as_ptr(),
            one.len() as i32,
            other.as_ptr(),
            other.len() as i32,
            1,
        )
    };
    told == CSTR_EQUAL
}

/// Whether a company or a school has put rules in, or that cannot be told.
fn has_company_rules() -> bool {
    COMPANY_RULES.iter().any(|name| {
        let name = wide(OsStr::new(name));
        let mut key = std::ptr::null_mut();
        // SAFETY: the name ends in a zero, and `key` takes the one that is opened.
        let opened = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                name.as_ptr(),
                0,
                KEY_QUERY_VALUE,
                &mut key,
            )
        };
        match opened {
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => return false,
            ERROR_SUCCESS => {}
            _ => return true,
        }
        let mut values = 0;
        // SAFETY: the key is open and closed once. What is not wanted is null.
        let asked = unsafe {
            let asked = RegQueryInfoKeyW(
                key,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut values,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            RegCloseKey(key);
            asked
        };
        asked != ERROR_SUCCESS || values > 0
    })
}

/// What the run with administrator rights does.
fn put_in(java: &Path, ports: &[PortKey], over_block: bool) -> std::result::Result<(), NotAllowed> {
    let _held = hold_java(java).ok_or(NotAllowed::JavaPlace)?;
    let java_file = java.to_str().ok_or(NotAllowed::JavaPlace)?;
    let failed = |_| NotAllowed::Failed;
    with_com(|| {
        let firewall = read(java, false).map_err(failed)?;
        let steps = plan(&firewall.policy, ports, over_block)?;
        // The new ones first: should one fail, what blocks is still there and
        // nothing has been opened.
        let profiles = firewall.policy.profiles.iter();
        let profiles = profiles.fold(0, |all, profile| all | profile.bit);
        for port in steps.add {
            // SAFETY: COM is on.
            unsafe { add(&firewall.list, java_file, port, profiles) }.map_err(failed)?;
        }
        for at in steps.remove {
            // The rules above could be changed, so it is this one that cannot be.
            // SAFETY: COM is on.
            unsafe { remove(&firewall.list, &firewall.rules[at]) }
                .map_err(|_| NotAllowed::Managed)?;
        }
        // Windows says that a rule was put in also where it does not count.
        let firewall = read(java, false).map_err(failed)?;
        match plan(&firewall.policy, ports, over_block) {
            Ok(left) if left.is_empty() => Ok(()),
            _ => Err(NotAllowed::Failed),
        }
    })
}

/// Lets `java` be reached at `port` on the kinds of network in `profiles`: those
/// that are on, so that a PC that is carried elsewhere does not stay open there.
///
/// # Safety
/// COM is on.
unsafe fn add(
    list: &INetFwRules,
    java: &str,
    port: PortKey,
    profiles: i32,
) -> windows::core::Result<()> {
    let (name, proto) = match port.proto {
        Proto::Tcp => ("TCP", TCP),
        Proto::Udp => ("UDP", UDP),
    };
    let name = format!("{}: {name} {}", crate::APP_NAME, port.number);
    // SAFETY: as in `read`.
    unsafe {
        let rule: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER)?;
        rule.SetName(&BSTR::from(name))?;
        rule.SetApplicationName(&BSTR::from(java))?;
        // The ports are only taken once there is a protocol that has some.
        rule.SetProtocol(proto)?;
        rule.SetLocalPorts(&BSTR::from(port.number.to_string()))?;
        rule.SetDirection(NET_FW_RULE_DIR_IN)?;
        rule.SetProfiles(profiles)?;
        rule.SetAction(NET_FW_ACTION_ALLOW)?;
        rule.SetEnabled(VARIANT_TRUE)?;
        list.Add(&rule)
    }
}

/// Takes away just this rule. Windows removes by name, and those it makes for one
/// Java are named like those for every other, so it gets a name of its own first.
///
/// # Safety
/// COM is on.
unsafe fn remove(list: &INetFwRules, rule: &INetFwRule) -> windows::core::Result<()> {
    let own = format!("{}: {}", crate::APP_NAME, uuid::Uuid::new_v4());
    let own = BSTR::from(own);
    // SAFETY: as in `read`.
    unsafe {
        let before = rule.Name()?;
        rule.SetName(&own)?;
        let removed = list.Remove(&own);
        if removed.is_err() {
            let _ = rule.SetName(&before);
        }
        removed
    }
}

/// Starts the app once more as an administrator, which Windows asks the user
/// about, and waits for its end.
fn run_as_admin(line: &str) -> Result<()> {
    let failed = |_| Error::Firewall(NotAllowed::Failed);
    let app = std::env::current_exe().map_err(failed)?;
    let verb = wide(OsStr::new("runas"));
    let app = wide(app.as_os_str());
    let line = wide(OsStr::new(line));
    // Not where the app happens to stand.
    let mut folder = [0u16; 260];
    // SAFETY: the text has the length that is given.
    let length = unsafe { GetSystemDirectoryW(folder.as_mut_ptr(), folder.len() as u32) };
    if length == 0 || length as usize >= folder.len() {
        return Err(Error::Firewall(NotAllowed::Failed));
    }
    let mut start = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: verb.as_ptr(),
        lpFile: app.as_ptr(),
        lpParameters: line.as_ptr(),
        lpDirectory: folder.as_ptr(),
        nShow: SW_HIDE,
        ..Default::default()
    };
    // SAFETY: `start` says its own size, and its strings end in a zero and outlive
    // the call.
    let refused = with_com(|| unsafe {
        let started = ShellExecuteExW(&mut start) != 0;
        (!started).then(|| GetLastError())
    });
    match refused {
        Some(ERROR_CANCELLED) => return Err(Error::Cancelled),
        Some(_) => return Err(Error::Firewall(NotAllowed::Failed)),
        None if start.hProcess.is_null() => return Err(Error::Firewall(NotAllowed::Failed)),
        None => {}
    }
    let mut code = 0;
    // SAFETY: the handle is this function's own and closed once.
    let ended = unsafe {
        let ended = WaitForSingleObject(start.hProcess, RUN_LIMIT_MS) == WAIT_OBJECT_0
            && GetExitCodeProcess(start.hProcess, &mut code) != 0;
        CloseHandle(start.hProcess);
        ended
    };
    match code.cast_signed() {
        0 if ended => Ok(()),
        code => Err(Error::Firewall(NotAllowed::of_code(code))),
    }
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::UI::Shell::CommandLineToArgvW;

    use super::*;

    const PRIVATE: i32 = NET_FW_PROFILE2_PRIVATE.0;
    const PUBLIC: i32 = NET_FW_PROFILE2_PUBLIC.0;
    const EVERY: i32 = i32::MAX;

    const GAME: PortKey = tcp(25565);
    const VOICE: PortKey = PortKey {
        number: 24454,
        proto: Proto::Udp,
    };

    const fn tcp(number: u16) -> PortKey {
        PortKey {
            number,
            proto: Proto::Tcp,
        }
    }

    fn profile(bit: i32) -> Profile {
        Profile {
            bit,
            on: true,
            blocks_all: false,
            lets_by_default: false,
        }
    }

    fn policy(rules: Vec<Rule>) -> Policy {
        Policy {
            profiles: vec![profile(PRIVATE)],
            changes: Changes::Count,
            company_rules: false,
            rules,
        }
    }

    fn rule(blocks: bool, app: App, proto: Option<Proto>, ports: &str) -> Rule {
        Rule {
            app,
            blocks,
            proto,
            ports: ports_of(ports),
            profiles: EVERY,
            scope: Scope::Everyone,
        }
    }

    fn lets(app: App, ports: &str) -> Rule {
        rule(false, app, Some(Proto::Tcp), ports)
    }

    fn blocks(app: App, ports: &str) -> Rule {
        rule(true, app, Some(Proto::Tcp), ports)
    }

    fn on(rule: Rule, profiles: i32) -> Rule {
        Rule { profiles, ..rule }
    }

    fn within(rule: Rule, scope: Scope) -> Rule {
        Rule { scope, ..rule }
    }

    const SHUT: Wall = Wall::Blocked { by_rule: false };
    const SHUT_BY_RULE: Wall = Wall::Blocked { by_rule: true };

    #[test]
    fn the_rules_decide_whether_the_game_is_let_in() {
        use App::{Any, Other, This, Unsure};
        let cases = [
            ("no rule", vec![], SHUT),
            ("this Java", vec![lets(This, "*")], Wall::Open),
            (
                "this Java, no ports named",
                vec![lets(This, "")],
                Wall::Open,
            ),
            ("this port", vec![lets(This, "25565")], Wall::Open),
            ("another port", vec![lets(This, "25566")], SHUT),
            ("a list", vec![lets(Any, "80,25565, 90")], Wall::Open),
            ("a range", vec![lets(Any, "25000-26000")], Wall::Open),
            (
                "the ends of ranges",
                vec![lets(Any, "1-25564,25566-65535")],
                SHUT,
            ),
            ("a port by name", vec![lets(Any, "RPC")], SHUT),
            ("another program", vec![lets(Other, "*")], SHUT),
            ("maybe this Java", vec![lets(Unsure, "*")], Wall::Unknown),
            (
                "both protocols",
                vec![rule(false, This, None, "")],
                Wall::Open,
            ),
            (
                "UDP only",
                vec![rule(false, This, Some(Proto::Udp), "*")],
                SHUT,
            ),
            (
                "on another network",
                vec![on(lets(This, "*"), PUBLIC)],
                SHUT,
            ),
            (
                "only from home",
                vec![within(lets(This, "*"), Scope::Some)],
                SHUT,
            ),
            (
                "for a service",
                vec![within(lets(Any, "*"), Scope::NoServer)],
                SHUT,
            ),
            // What blocks goes first, in whatever order they come.
            (
                "blocked Java",
                vec![lets(This, "*"), blocks(This, "*")],
                SHUT_BY_RULE,
            ),
            (
                "blocked Java first",
                vec![blocks(This, "*"), lets(This, "*")],
                SHUT_BY_RULE,
            ),
            (
                "blocked port",
                vec![lets(This, "*"), blocks(Any, "25565")],
                SHUT,
            ),
            (
                "blocked twice",
                vec![blocks(Any, "25565"), blocks(This, "*")],
                SHUT_BY_RULE,
            ),
            (
                "another port blocked",
                vec![lets(This, "*"), blocks(This, "80")],
                Wall::Open,
            ),
            (
                "another program blocked",
                vec![lets(This, "*"), blocks(Other, "*")],
                Wall::Open,
            ),
            (
                "blocked on another network",
                vec![lets(This, "*"), on(blocks(This, "*"), PUBLIC)],
                Wall::Open,
            ),
            (
                "maybe blocked",
                vec![lets(This, "*"), blocks(Unsure, "*")],
                Wall::Unknown,
            ),
            (
                "a named port blocked",
                vec![lets(This, "*"), blocks(Any, "RPC")],
                Wall::Unknown,
            ),
            (
                "someone blocked",
                vec![lets(This, "*"), within(blocks(Any, "*"), Scope::Some)],
                Wall::Unknown,
            ),
            (
                "a service blocked",
                vec![lets(This, "*"), within(blocks(Any, "*"), Scope::NoServer)],
                Wall::Open,
            ),
        ];
        for (name, rules, wall) in cases {
            assert_eq!(reckon(&policy(rules), &[GAME]), wall, "{name}");
        }
    }

    #[test]
    fn the_worst_of_all_ports_and_networks_counts() {
        let both = || {
            vec![
                lets(App::This, "25565"),
                rule(false, App::This, Some(Proto::Udp), "24454"),
            ]
        };
        assert_eq!(reckon(&policy(both()), &[GAME, VOICE]), Wall::Open);
        assert_eq!(reckon(&policy(both()), &[GAME, VOICE, tcp(8100)]), SHUT);

        let two = |rules| Policy {
            profiles: vec![profile(PRIVATE), profile(PUBLIC)],
            ..policy(rules)
        };
        assert_eq!(reckon(&two(both()), &[GAME]), Wall::Open);
        let at_home = vec![on(lets(App::This, "*"), PRIVATE)];
        assert_eq!(reckon(&two(at_home), &[GAME]), SHUT);
    }

    #[test]
    fn what_the_firewall_is_set_to_goes_before_its_rules() {
        let with = |change: fn(&mut Policy)| {
            let mut policy = policy(vec![lets(App::This, "*")]);
            change(&mut policy);
            reckon(&policy, &[GAME])
        };
        assert_eq!(with(|_| {}), Wall::Open);
        assert_eq!(with(|policy| policy.profiles[0].blocks_all = true), SHUT);
        assert_eq!(with(|policy| policy.changes = Changes::AllBlocked), SHUT);
        assert_eq!(
            with(|policy| policy.changes = Changes::Managed),
            Wall::Unknown
        );
        assert_eq!(with(|policy| policy.company_rules = true), Wall::Unknown);
        assert_eq!(with(|policy| policy.profiles.clear()), Wall::Unknown);
        let off = |policy: &mut Policy| {
            policy.profiles[0].on = false;
            policy.rules = vec![blocks(App::This, "*")];
        };
        assert_eq!(with(off), Wall::Open);
        let lets_all = |policy: &mut Policy| {
            policy.profiles[0].lets_by_default = true;
            policy.rules.clear();
        };
        assert_eq!(with(lets_all), Wall::Open);
    }

    fn steps(add: &[PortKey], remove: &[usize]) -> std::result::Result<Steps, NotAllowed> {
        Ok(Steps {
            add: add.to_vec(),
            remove: remove.to_vec(),
        })
    }

    #[test]
    fn a_rule_is_only_put_in_where_none_lets_in_yet() {
        let ports = [GAME, VOICE];
        assert_eq!(plan(&policy(vec![]), &ports, false), steps(&ports, &[]));
        let some = policy(vec![lets(App::This, "25565")]);
        assert_eq!(plan(&some, &ports, false), steps(&[VOICE], &[]));
        let all = policy(vec![rule(false, App::This, None, "")]);
        assert_eq!(plan(&all, &ports, false), steps(&[], &[]));
        // One for the PC's other network does not do.
        let elsewhere = policy(vec![on(lets(App::This, "*"), PUBLIC)]);
        assert_eq!(plan(&elsewhere, &[GAME], false), steps(&[GAME], &[]));
    }

    #[test]
    fn only_what_blocks_this_java_goes_and_only_if_that_was_asked_for() {
        let rules = || {
            policy(vec![
                blocks(App::Other, "*"),
                blocks(App::This, "*"),
                blocks(App::Unsure, "*"),
                lets(App::This, "*"),
                // Neither is in the way of the game.
                blocks(App::This, "80"),
                on(blocks(App::This, "*"), PUBLIC),
                within(blocks(App::This, "*"), Scope::Some),
            ])
        };
        assert_eq!(plan(&rules(), &[GAME], true), steps(&[], &[1]));
        assert_eq!(plan(&rules(), &[GAME], false), Err(NotAllowed::ThisJava));
    }

    #[test]
    fn nothing_is_done_where_it_would_not_help() {
        let foreign = policy(vec![blocks(App::This, "*"), blocks(App::Any, "25565")]);
        assert_eq!(plan(&foreign, &[GAME], true), Err(NotAllowed::OtherRule));
        let with = |change: fn(&mut Policy)| {
            let mut policy = policy(vec![]);
            change(&mut policy);
            plan(&policy, &[GAME], true)
        };
        let managed = with(|policy| policy.changes = Changes::Managed);
        assert_eq!(managed, Err(NotAllowed::Managed));
        let blocked = with(|policy| policy.changes = Changes::AllBlocked);
        assert_eq!(blocked, Err(NotAllowed::AllBlocked));
        let blocked = with(|policy| policy.profiles[0].blocks_all = true);
        assert_eq!(blocked, Err(NotAllowed::AllBlocked));
        let offline = with(|policy| policy.profiles.clear());
        assert_eq!(offline, Err(NotAllowed::Failed));
    }

    /// How the C library and Rust take a command line apart.
    fn taken_apart(line: &str) -> Vec<OsString> {
        let line = wide(OsStr::new(&format!("\"C:\\app.exe\" {line}")));
        let mut count = 0;
        // SAFETY: the line ends in a zero. What comes back is `count` strings that
        // end in one, in memory that is left to the end of the test.
        unsafe {
            let args = CommandLineToArgvW(line.as_ptr(), &mut count);
            (1..count as usize)
                .map(|at| {
                    let text = windows::core::PCWSTR(*args.add(at));
                    text.to_string().unwrap().into()
                })
                .collect()
        }
    }

    #[test]
    fn what_is_asked_for_arrives_as_it_was_sent() {
        for java in [
            r"C:\Java\bin\java.exe",
            r"D:\내 자바 (25)\bin 'x' & ^ $(a)\java.exe",
            r"C:\a  b\--allow-in-firewall-over-block\JAVA.EXE",
        ] {
            for over_block in [false, true] {
                let args = taken_apart(&command_line(java, &[GAME, VOICE], over_block));
                let mut got = None;
                let code = answer_with(args.into_iter(), |java, ports, over_block| {
                    got = Some((java.to_path_buf(), ports.to_vec(), over_block));
                    Ok(())
                });
                assert_eq!(code, Some(0));
                assert_eq!(got, Some((java.into(), vec![GAME, VOICE], over_block)));
            }
        }
    }

    #[test]
    fn nothing_is_done_if_one_part_is_not_as_it_should_be() {
        const JAVA: &str = r"C:\Java\bin\java.exe";
        let refused = |args: &[&str]| {
            let given = [ALLOW].iter().chain(args).map(OsString::from);
            let code = answer_with(given, |_, _, _| panic!("{args:?} was taken"));
            assert_eq!(code, Some(NotAllowed::Failed.code()));
        };
        refused(&[]);
        refused(&[JAVA]);
        for port in [
            "",
            "25565",
            "tcp",
            "tcp:",
            "tcp:0",
            "tcp:65536",
            "tcp:-1",
            "tcp:+80",
            "tcp:080",
            "tcp: 80",
            "tcp:80 ",
            "tcp:80,81",
            "tcp:80-90",
            "tcp:*",
            "TCP:80",
            "icmp:80",
            "tcp:80:90",
            "--demo",
        ] {
            refused(&[JAVA, port]);
            refused(&[JAVA, "tcp:25565", port]);
        }
        refused(&[JAVA, "tcp:80", "tcp:80"]);
        let many: Vec<String> = (1..=MAX_PORTS + 1).map(|at| format!("udp:{at}")).collect();
        let many = [JAVA].into_iter().chain(many.iter().map(String::as_str));
        refused(&many.collect::<Vec<_>>());
        for java in [
            "",
            "java.exe",
            r"bin\java.exe",
            r"\Java\java.exe",
            r"C:java.exe",
            r"C:\Java\javaw.exe",
            r"C:\Java\java.exe\",
            r"C:\Java\java.exe ",
            r"C:\Java\java.exe.",
            r"C:\Java\..\java.exe",
            r"C:\Java\.\java.exe",
            r"C:\\Java\java.exe",
            r"C:/Java/java.exe",
            r"C:\Java\other.exe:java.exe",
            r"C:\%PATH%\java.exe",
            "C:\\a\nb\\java.exe",
            r#"C:\a"b\java.exe"#,
            r"\\pc\share\java.exe",
            r"\\?\C:\Java\java.exe",
            r"\\.\C:\Java\java.exe",
        ] {
            refused(&[java, "tcp:25565"]);
        }
    }

    #[test]
    fn any_other_start_of_the_app_is_left_alone() {
        for args in [&[][..], &["--demo"], &["--tray", ALLOW], &["--allow"]] {
            let args = args.iter().map(OsString::from);
            assert_eq!(answer_with(args, |_, _, _| panic!("this was taken")), None);
        }
    }

    #[test]
    fn why_it_failed_comes_back_through_the_exit_code() {
        for why in NotAllowed::ALL {
            let args = [ALLOW, r"C:\java.exe", "tcp:1"].map(OsString::from);
            let code = answer_with(args.into_iter(), |_, _, _| Err(why)).unwrap();
            assert_eq!(NotAllowed::of_code(code), why);
        }
        for code in [1, 101, -1_073_741_819] {
            assert_eq!(NotAllowed::of_code(code), NotAllowed::Failed);
        }
    }

    /// A `java.exe` that is none, by its real path.
    fn java_in(dir: &Path) -> PathBuf {
        let bin = dir.join("bin");
        std::fs::create_dir(&bin).unwrap();
        let java = bin.join("java.exe");
        std::fs::write(&java, "").unwrap();
        resolved(&java).unwrap()
    }

    #[test]
    fn a_java_is_held_only_if_no_link_is_on_the_way() {
        let temp = tempfile::tempdir().unwrap();
        let java = java_in(temp.path());
        let home = java.parent().unwrap().parent().unwrap();
        let held = hold_java(&java).unwrap();
        assert!(std::fs::rename(home.join("bin"), home.join("moved")).is_err());
        assert!(std::fs::remove_file(&java).is_err());
        drop(held);

        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([home.join("linked"), home.join("bin")])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        assert!(hold_java(&home.join(r"linked\java.exe")).is_none());

        // Another spelling, a folder of that name, and nothing at all.
        assert!(hold_java(&home.join(r"BIN\java.exe")).is_none());
        std::fs::create_dir_all(home.join(r"folder\java.exe")).unwrap();
        assert!(hold_java(&home.join(r"folder\java.exe")).is_none());
        assert!(hold_java(&home.join(r"none\java.exe")).is_none());
    }

    #[test]
    fn a_rule_is_for_this_java_only_by_its_own_path() {
        let temp = tempfile::tempdir().unwrap();
        let java = java_in(temp.path());
        let text = java.to_str().unwrap();
        let of = |name: &str| app_of(name, &java, true);
        assert!(of("") == App::Any);
        assert!(of(text) == App::This);
        assert!(of(&text.to_uppercase()) == App::This);
        assert!(of("System") == App::Other);
        assert!(of(&text.replace("java.exe", "javaw.exe")) == App::Other);
        assert!(of(&text.replace("bin", "other")) == App::Other);
        assert!(of(r"\\pc\share\java.exe") == App::Other);
        assert!(of(r"%ProgramFiles%\java.exe") == App::Unsure);
        // The same file by a way round.
        let round = text.replace(r"\bin\", r"\bin\..\bin\");
        assert!(of(&round) == App::Unsure);
        // With administrator rights no such path is opened.
        assert!(app_of(&text.replace("bin", "other"), &java, false) == App::Unsure);
    }

    #[test]
    fn only_ports_that_are_to_be_open_count_and_each_once() {
        let port = |number, open| Port {
            what: crate::reach::What::Own,
            name: String::new(),
            number,
            proto: Proto::Tcp,
            open,
        };
        let ports = [port(1, true), port(2, false), port(1, true)];
        assert_eq!(keys(&ports), [tcp(1)]);
    }

    /// Reads and changes nothing. What it says depends on the PC.
    #[test]
    #[ignore = "reads the firewall of this PC"]
    fn the_rules_of_this_pc_can_be_read() {
        let temp = tempfile::tempdir().unwrap();
        let java = java_in(temp.path());
        let start = std::time::Instant::now();
        let (rules, wall) = with_com(|| {
            let firewall = read(&java, true).unwrap();
            let policy = &firewall.policy;
            (policy.rules.len(), reckon(policy, &[GAME]))
        });
        println!("{rules} rules, {wall:?}, {:?}", start.elapsed());
        assert!(rules > 0);
        // Nobody has made a rule for a file that was made just now.
        assert_ne!(wall, SHUT_BY_RULE);
    }

    /// Puts rules in the firewall of this PC for files of its own named
    /// `java.exe`, with one that blocks, and takes them all away again. To be run
    /// from a terminal with administrator rights, and only after asking the user.
    #[test]
    #[ignore = "changes the firewall of this PC, as an administrator"]
    fn real_rules_are_put_in_and_only_those_of_this_java_go() {
        let temp = tempfile::tempdir().unwrap();
        let mut javas = Vec::new();
        for name in ["one", "two"] {
            let dir = temp.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            javas.push(java_in(&dir));
        }
        let ports = [
            tcp(49_321),
            PortKey {
                proto: Proto::Udp,
                ..tcp(49_322)
            },
        ];
        let of = |java: &Path| {
            let firewall = read(java, true).unwrap();
            let wall = reckon(&firewall.policy, &ports);
            let rules = firewall.policy.rules.iter().zip(firewall.rules);
            let own = rules.filter(|(rule, _)| rule.app == App::This);
            (
                wall,
                own.map(|(_, rule)| rule).collect::<Vec<_>>(),
                firewall.list,
            )
        };
        let clean = || {
            for java in &javas {
                let (_, rules, list) = of(java);
                for rule in rules {
                    // SAFETY: COM is on.
                    unsafe { remove(&list, &rule) }.unwrap();
                }
            }
        };
        let tried = with_com(|| {
            let tried = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // As Windows makes them, with one name for all.
                for java in &javas {
                    let (_, _, list) = of(java);
                    // SAFETY: COM is on.
                    unsafe {
                        let rule: INetFwRule =
                            CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER).unwrap();
                        rule.SetName(&BSTR::from("oli server manager: test"))
                            .unwrap();
                        let name = BSTR::from(java.to_str().unwrap());
                        rule.SetApplicationName(&name).unwrap();
                        rule.SetProtocol(TCP).unwrap();
                        rule.SetDirection(NET_FW_RULE_DIR_IN).unwrap();
                        rule.SetAction(NET_FW_ACTION_BLOCK).unwrap();
                        rule.SetEnabled(VARIANT_TRUE).unwrap();
                        list.Add(&rule).unwrap();
                    }
                    assert_eq!(of(java).0, SHUT_BY_RULE);
                }
                assert_eq!(put_in(&javas[0], &ports, false), Err(NotAllowed::ThisJava));
                assert_eq!(put_in(&javas[0], &ports, true), Ok(()));
                let (wall, rules, _) = of(&javas[0]);
                assert_eq!((wall, rules.len()), (Wall::Open, 2));
                // Once more puts in nothing.
                assert_eq!(put_in(&javas[0], &ports, false), Ok(()));
                assert_eq!(of(&javas[0]).1.len(), 2);
                // The other one keeps what blocks it, and then the first one keeps
                // its rules, which have the same names.
                assert_eq!(of(&javas[1]).0, SHUT_BY_RULE);
                assert_eq!(put_in(&javas[1], &ports, true), Ok(()));
                assert_eq!(of(&javas[0]).1.len(), 2);
                assert_eq!(of(&javas[1]).1.len(), 2);
            }));
            clean();
            for java in &javas {
                assert_eq!(of(java).1.len(), 0);
            }
            tried
        });
        if let Err(why) = tried {
            std::panic::resume_unwind(why);
        }
    }
}
