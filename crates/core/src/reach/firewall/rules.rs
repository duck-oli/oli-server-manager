//! The rules of the firewall of Windows, read and written through COM.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, VARIANT_FALSE};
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
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
use windows_sys::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, RegCloseKey, RegOpenKeyExW, RegQueryInfoKeyW,
};

use super::admin::{Site, our_name};
use super::place::{Stop, hold, is_java};
use super::policy::{App, Changes, Policy, Profile, Rule, Scope, ports_of};
use super::{NotAllowed, wide};
use crate::files::handles::Identity;
use crate::reach::{PortKey, Proto};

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

/// The `java.exe` that is asked about.
pub(super) struct Java {
    pub(super) path: PathBuf,
    pub(super) id: Identity,
}

impl Java {
    fn is_at(&self, path: &str) -> bool {
        self.path.to_str().is_some_and(|java| same_name(path, java))
    }
}

/// The firewall as it was read, with the rules themselves beside what
/// [`Policy::rules`] says of them.
pub(super) struct Firewall {
    pub(super) policy: Policy,
    rules: Vec<INetFwRule>,
}

/// Runs `work` with COM, which is started and ended on this thread. What `work`
/// takes from COM must not outlive it.
pub(super) fn with_com<T>(work: impl FnOnce() -> Result<T, NotAllowed>) -> Result<T, NotAllowed> {
    struct Com;
    impl Drop for Com {
        fn drop(&mut self) {
            // SAFETY: ends the start below, on the same thread.
            unsafe { CoUninitialize() };
        }
    }
    // SAFETY: takes flags only.
    let started =
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    // A thread that has COM in another way keeps it: the firewall takes both.
    let _com = if started.is_ok() {
        Some(Com)
    } else if started == RPC_E_CHANGED_MODE {
        None
    } else {
        return Err(NotAllowed::Failed);
    };
    work()
}

/// # Safety
/// COM is on.
unsafe fn policy() -> windows::core::Result<INetFwPolicy2> {
    // SAFETY: as in `read`.
    unsafe { CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER) }
}

/// # Safety
/// COM is on.
unsafe fn list() -> windows::core::Result<INetFwRules> {
    // SAFETY: as in `read`.
    unsafe { policy()?.Rules() }
}

/// Reads the firewall for this `java.exe`.
pub(super) fn read(java: &Java) -> windows::core::Result<Firewall> {
    // SAFETY: COM is on, see `with_com`. Every call here takes and gives values
    // that the crate owns and frees.
    unsafe {
        let firewall = policy()?;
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
            if let Some(told) = rule_of(&rule, java)? {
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

/// What counts of a rule, or `None` if it says nothing about a server: it is for
/// what goes out, or for neither TCP nor UDP, or off and not for this `java.exe`.
///
/// # Safety
/// COM is on.
unsafe fn rule_of(rule: &INetFwRule, java: &Java) -> windows::core::Result<Option<Rule>> {
    // SAFETY: as in `read`.
    unsafe {
        if rule.Direction()? != NET_FW_RULE_DIR_IN {
            return Ok(None);
        }
        let on = rule.Enabled()?.as_bool();
        let name = rule.ApplicationName()?.to_string();
        if !on && !java.is_at(&name) {
            return Ok(None);
        }
        let proto = match rule.Protocol()? {
            TCP => Some(Proto::Tcp),
            UDP => Some(Proto::Udp),
            ANY_PROTOCOL => None,
            _ => return Ok(None),
        };
        Ok(Some(Rule {
            on,
            ours: rule.Name()?.to_string().starts_with(&our_name("")),
            app: app_of(&name, java),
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
fn app_of(name: &str, java: &Java) -> App {
    if name.is_empty() {
        return App::Any;
    }
    if java.is_at(name) {
        return App::This;
    }
    // A share is not on this PC, and asking for it would tell another one.
    let device = name.starts_with(r"\\?\") || name.starts_with(r"\\.\");
    if !is_java(name) || (name.starts_with(r"\\") && !device) {
        return App::Other;
    }
    if name.contains('%') {
        return App::Unsure;
    }
    match hold(Path::new(name)) {
        Ok(held) if held.id != java.id => App::Other,
        Err(Stop::Gone) => App::Other,
        Ok(_) | Err(Stop::Unsure) => App::Unsure,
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

/// The firewall of this PC, for the run that may change it. It is only made and
/// used with COM on.
pub(super) struct OfThisPc<'a> {
    pub(super) java: &'a Java,
}

impl Site for OfThisPc<'_> {
    type Rule = INetFwRule;

    fn read(&self) -> Option<(Policy, Vec<INetFwRule>)> {
        let firewall = read(self.java).ok()?;
        Some((firewall.policy, firewall.rules))
    }

    fn add(&self, own: &str, port: PortKey, profiles: i32) -> Option<INetFwRule> {
        // SAFETY: COM is on.
        unsafe { add(self.java.path.to_str()?, own, port, profiles) }.ok()
    }

    fn rename(&self, rule: &INetFwRule, name: &str) -> bool {
        // SAFETY: COM is on.
        unsafe { rule.SetName(&BSTR::from(name)) }.is_ok()
    }

    fn switch(&self, rule: &INetFwRule, on: bool) -> bool {
        // SAFETY: COM is on.
        unsafe { rule.SetEnabled(on.into()) }.is_ok()
    }

    fn still_blocks(&self, rule: &INetFwRule) -> bool {
        // SAFETY: COM is on.
        let told = unsafe { rule_of(rule, self.java) };
        matches!(told, Ok(Some(rule)) if rule.on && rule.blocks && rule.app == App::This)
    }

    fn remove(&self, own: &str) -> bool {
        // SAFETY: COM is on.
        unsafe { list().and_then(|list| list.Remove(&BSTR::from(own))) }.is_ok()
    }
}

/// Puts in a rule that lets `java` be reached at `port` on the kinds of network in
/// `profiles`, switched off, and gives back the one that is in the list then.
///
/// # Safety
/// COM is on.
unsafe fn add(
    java: &str,
    own: &str,
    port: PortKey,
    profiles: i32,
) -> windows::core::Result<INetFwRule> {
    let proto = match port.proto {
        Proto::Tcp => TCP,
        Proto::Udp => UDP,
    };
    let own = BSTR::from(own);
    // SAFETY: as in `read`.
    unsafe {
        let list = list()?;
        let rule: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER)?;
        rule.SetName(&own)?;
        rule.SetApplicationName(&BSTR::from(java))?;
        // The ports are only taken once there is a protocol that has some.
        rule.SetProtocol(proto)?;
        rule.SetLocalPorts(&BSTR::from(port.number.to_string()))?;
        rule.SetDirection(NET_FW_RULE_DIR_IN)?;
        rule.SetProfiles(profiles)?;
        rule.SetAction(NET_FW_ACTION_ALLOW)?;
        rule.SetEnabled(VARIANT_FALSE)?;
        list.Add(&rule)?;
        list.Item(&own)
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Foundation::{S_FALSE, VARIANT_TRUE};
    use windows::Win32::System::Com::COINIT_MULTITHREADED;

    use super::super::Wall;
    use super::super::admin::{change, own_name};
    use super::super::place::tests::{java_in, junction};
    use super::super::policy::reckon;
    use super::*;

    const PORTS: [PortKey; 2] = [
        PortKey {
            number: 49_321,
            proto: Proto::Tcp,
        },
        PortKey {
            number: 49_322,
            proto: Proto::Udp,
        },
    ];

    fn java_at(path: PathBuf) -> Java {
        let id = hold(&path).unwrap().id;
        Java { path, id }
    }

    #[test]
    fn a_rule_is_for_this_java_only_by_its_own_path() {
        let temp = tempfile::tempdir().unwrap();
        let java = java_at(java_in(temp.path()));
        let text = java.path.to_str().unwrap();
        let of = |name: &str| app_of(name, &java);
        assert!(of("") == App::Any);
        assert!(of(text) == App::This);
        assert!(of(&text.to_uppercase()) == App::This);
        assert!(of("System") == App::Other);
        assert!(of(&text.replace("java.exe", "javaw.exe")) == App::Other);
        assert!(of(&text.replace("bin", "other")) == App::Other);
        assert!(of(r"\\pc\share\java.exe") == App::Other);
        for unsure in [r"%ProgramFiles%\java.exe", "java.exe", r"\\?\C:\java.exe"] {
            assert!(of(unsure) == App::Unsure, "{unsure}");
        }
        assert!(of(&text.replace(r"\bin\", r"\bin\..\bin\")) == App::Unsure);

        // Another file is another program, but where a link leads is not looked at.
        let home = java.path.parent().unwrap().parent().unwrap();
        std::fs::create_dir(home.join("other")).unwrap();
        std::fs::write(home.join(r"other\java.exe"), "").unwrap();
        assert!(of(&text.replace("bin", "other")) == App::Other);
        junction(&home.join("linked"), &home.join("bin"));
        assert!(of(&text.replace("bin", "linked")) == App::Unsure);
        junction(&home.join("away"), &home.join("other"));
        assert!(of(&text.replace("bin", "away")) == App::Unsure);
        std::fs::hard_link(&java.path, home.join("java.exe")).unwrap();
        assert!(of(&text.replace(r"bin\", "")) == App::Unsure);
    }

    #[test]
    fn com_is_used_as_the_thread_has_it() {
        // SAFETY: started and ended once on this thread.
        unsafe {
            assert!(CoInitializeEx(None, COINIT_MULTITHREADED).is_ok());
            assert_eq!(with_com(|| Ok(1)), Ok(1));
            assert_eq!(CoInitializeEx(None, COINIT_MULTITHREADED), S_FALSE);
            CoUninitialize();
            CoUninitialize();
        }
        assert_eq!(with_com(|| Ok(2)), Ok(2));
    }

    /// Reads and changes nothing. What it says depends on the PC.
    #[test]
    #[ignore = "reads the firewall of this PC"]
    fn the_rules_of_this_pc_can_be_read() {
        let temp = tempfile::tempdir().unwrap();
        let java = java_at(java_in(temp.path()));
        let start = std::time::Instant::now();
        let policy = with_com(|| Ok(read(&java).unwrap().policy)).unwrap();
        let wall = reckon(&policy, &PORTS);
        let unsure = policy.rules.iter().filter(|rule| rule.app == App::Unsure);
        let (rules, unsure) = (policy.rules.len(), unsure.count());
        println!(
            "{rules} rules, {unsure} unsure, {wall:?}, {:?}",
            start.elapsed()
        );
        assert!(rules > 0);
        // Nobody has made a rule for a file that was made just now.
        assert_ne!(wall, Wall::Blocked { by_rule: true });
    }

    /// Puts rules in the firewall of this PC for files of its own named
    /// `java.exe`, with some that block, and takes them all away again. To be run
    /// from a terminal with administrator rights, and only after asking the user.
    #[test]
    #[ignore = "changes the firewall of this PC, as an administrator"]
    fn real_rules_are_put_in_and_only_those_of_this_java_are_switched() {
        const SHUT: Wall = Wall::Blocked { by_rule: true };
        let temp = tempfile::tempdir().unwrap();
        let javas = ["one", "two"].map(|name| {
            let dir = temp.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            java_at(java_in(&dir))
        });
        // The names of the rules for it, which are on, and what they come to.
        let of = |java: &Java| {
            let firewall = read(java).unwrap();
            let rules = firewall.policy.rules.iter().zip(&firewall.rules);
            let own = rules.filter(|(rule, _)| rule.app == App::This);
            // SAFETY: COM is on.
            let mut names: Vec<_> = own
                .map(|(rule, real)| (unsafe { real.Name() }.unwrap().to_string(), rule.on))
                .collect();
            names.sort();
            (reckon(&firewall.policy, &PORTS), names)
        };
        let clean = |java: &Java| {
            let firewall = read(java).unwrap();
            let site = OfThisPc { java };
            for (rule, real) in firewall.policy.rules.iter().zip(&firewall.rules) {
                if rule.app == App::This {
                    let own = own_name(PORTS[0]);
                    assert!(site.rename(real, &own) && site.remove(&own));
                }
            }
        };
        let block = |java: &Java| {
            // SAFETY: COM is on.
            unsafe {
                let rule: INetFwRule =
                    CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER).unwrap();
                // As Windows makes them, with one name for all.
                rule.SetName(&BSTR::from("oli server manager: test"))
                    .unwrap();
                let name = BSTR::from(java.path.to_str().unwrap());
                rule.SetApplicationName(&name).unwrap();
                rule.SetProtocol(ANY_PROTOCOL).unwrap();
                rule.SetDirection(NET_FW_RULE_DIR_IN).unwrap();
                rule.SetAction(NET_FW_ACTION_BLOCK).unwrap();
                rule.SetEnabled(VARIANT_TRUE).unwrap();
                list().unwrap().Add(&rule).unwrap();
            }
        };
        let run = |java, over_block, late: &dyn Fn() -> bool| {
            change(&OfThisPc { java }, &PORTS, over_block, late)
        };
        let named = |name: &str, on| (format!("oli server manager: {name}"), on);
        let blocked = (SHUT, vec![named("test", true)]);
        let ours = [named("TCP 49321", true), named("UDP 49322", true)];
        let open = (Wall::Open, [&ours[..], &[named("test", false)]].concat());
        let [one, two] = &javas;
        let mine = |firewall: &Firewall| {
            let mut rules = firewall.policy.rules.iter();
            rules.position(|rule| rule.app == App::This).unwrap()
        };
        with_com(|| {
            let tried = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                block(one);
                block(two);
                assert_eq!((of(one), of(two)), (blocked.clone(), blocked.clone()));
                assert_eq!(run(one, false, &|| false), Err(NotAllowed::ThisJava));
                // A rule that is at hand says what was done to it by another way.
                let (by_one, by_other) = (read(one).unwrap(), read(one).unwrap());
                let site = OfThisPc { java: one };
                assert!(site.still_blocks(&by_other.rules[mine(&by_other)]));
                assert!(site.switch(&by_one.rules[mine(&by_one)], false));
                assert!(!site.still_blocks(&by_other.rules[mine(&by_other)]));
                assert!(site.switch(&by_other.rules[mine(&by_other)], true));
                assert_eq!(of(one), blocked);
                // Out of time before each step, and at last once all is done.
                for steps in 0..6 {
                    let left = std::cell::Cell::new(steps);
                    let late = || left.replace(left.get().max(1) - 1) == 0;
                    assert_eq!(run(one, true, &late), Err(NotAllowed::Failed));
                    assert_eq!(of(one), blocked, "after {steps} steps");
                }
                assert_eq!(run(one, true, &|| false), Ok(()));
                assert_eq!((of(one), of(two)), (open.clone(), blocked.clone()));
                // Once more puts in nothing.
                assert_eq!(run(one, false, &|| false), Ok(()));
                assert_eq!(of(one), open);
                assert_eq!(run(two, true, &|| false), Ok(()));
                assert_eq!((of(one), of(two)), (open.clone(), open.clone()));
            }));
            for java in &javas {
                clean(java);
                assert_eq!(of(java).1.len(), 0);
            }
            if let Err(why) = tried {
                std::panic::resume_unwind(why);
            }
            Ok(())
        })
        .unwrap();
    }
}
