//! Whether this PC is on a net. Windows is asked once, for all who want to know, and
//! tells of itself from then on whenever that is another, or the addresses this PC
//! has are: the way to the net can be another while Windows says the same of it. It
//! also tells when the PC was asleep, after which no way to the net is what it was.

use std::{
    ffi::c_void,
    ptr::{null, null_mut},
    sync::{
        LazyLock, OnceLock,
        atomic::{AtomicI32, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use tokio::{
    sync::{Mutex, watch},
    task::spawn_blocking,
    time::Instant,
};
use windows_sys::Win32::{
    Foundation::HANDLE,
    NetworkManagement::IpHelper::{
        GetNetworkConnectivityHint, MIB_UNICASTIPADDRESS_ROW, MibAddInstance, MibDeleteInstance,
        NotifyNetworkConnectivityHintChange, NotifyUnicastIpAddressChange,
    },
    Networking::WinSock::{
        AF_UNSPEC, NL_NETWORK_CONNECTIVITY_HINT, NetworkConnectivityLevelHintLocalAccess,
        NetworkConnectivityLevelHintNone,
    },
    System::{
        Power::{
            DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, GetPwrCapabilities,
            PowerRegisterSuspendResumeNotification, SYSTEM_POWER_CAPABILITIES,
        },
        WindowsProgramming::QueryUnbiasedInterruptTime,
    },
    UI::WindowsAndMessaging::{DEVICE_NOTIFY_CALLBACK, PBT_APMRESUMEAUTOMATIC},
};

/// For how long one answer of Windows serves all who ask, where it does not tell of
/// itself.
const LOOK: Duration = Duration::from_secs(5);

/// No level of Windows': it has said nothing yet.
const NOT_TOLD: i32 = -1;

/// What Windows said last.
static LEVEL: AtomicI32 = AtomicI32::new(NOT_TOLD);
/// Another number each time it said something.
static CHANGES: LazyLock<watch::Sender<u64>> = LazyLock::new(|| watch::Sender::new(0));
/// Whether Windows tells of itself, once it was asked to.
static TOLD: OnceLock<bool> = OnceLock::new();
/// Whether it tells of all: also when the PC has slept.
static TOLD_OF_SLEEP: OnceLock<bool> = OnceLock::new();
#[cfg(test)]
static ASKED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Called by Windows, on a thread of its own.
unsafe extern "system" fn changed(_: *const c_void, hint: NL_NETWORK_CONNECTIVITY_HINT) {
    LEVEL.store(hint.ConnectivityLevel, Ordering::SeqCst);
    CHANGES.send_modify(|times| *times += 1);
}

/// Called by Windows, on a thread of its own, for each address of this PC that is
/// new, gone, or only said to live longer.
unsafe extern "system" fn address_changed(
    _: *const c_void,
    _: *const MIB_UNICASTIPADDRESS_ROW,
    kind: i32,
) {
    if is_new_or_gone(kind) {
        CHANGES.send_modify(|times| *times += 1);
    }
}

/// Called by Windows, on a thread of its own, when the PC goes to sleep and when it is
/// back.
unsafe extern "system" fn power_changed(_: *const c_void, kind: u32, _: *const c_void) -> u32 {
    if kind == PBT_APMRESUMEAUTOMATIC {
        CHANGES.send_modify(|times| *times += 1);
    }
    0
}

/// Has Windows tell of each sleep. `false` where it may not: nothing was found that says
/// it does so for the light sleep of newer PCs, in which some programs go on.
fn watch_sleep() -> bool {
    let mut can = SYSTEM_POWER_CAPABILITIES::default();
    // SAFETY: `can` outlives the call.
    if !unsafe { GetPwrCapabilities(&mut can) } || can.AoAc {
        return false;
    }
    // Windows reads it at any time until the program ends.
    let told = Box::leak(Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
        Callback: Some(power_changed),
        Context: null_mut(),
    }));
    let mut handle = null_mut();
    // SAFETY: `told` and `power_changed` are there as long as the program is, and
    // `handle` outlives the call. It is not given back, as with the net.
    let tells = unsafe {
        PowerRegisterSuspendResumeNotification(
            DEVICE_NOTIFY_CALLBACK,
            (&raw mut *told).cast(),
            &mut handle,
        )
    };
    tells == 0
}

/// Whether Windows tells of itself when the net is another and when the PC has slept, so
/// that nobody has to look now and then.
pub(crate) async fn tells() -> bool {
    let both = || watched() && *TOLD_OF_SLEEP.get_or_init(watch_sleep);
    spawn_blocking(both).await.unwrap_or(false)
}

/// Whether what Windows tells of an address is that it is new or gone.
fn is_new_or_gone(kind: i32) -> bool {
    [MibAddInstance, MibDeleteInstance].contains(&kind)
}

/// What was asked last where Windows does not tell, and when: one answer for all
/// who ask within `LOOK`, also at the same time.
#[derive(Default)]
struct Looks(Mutex<Option<(Instant, i32)>>);

static LOOKS: LazyLock<Looks> = LazyLock::new(Looks::default);

impl Looks {
    async fn level(&self, ask: impl FnOnce() -> Option<i32> + Send + 'static) -> i32 {
        let mut last = self.0.lock().await;
        if let Some((_, level)) = last.filter(|(at, _)| at.elapsed() < LOOK) {
            return level;
        }
        let level = spawn_blocking(ask).await.ok().flatten();
        let level = level.unwrap_or(NOT_TOLD);
        *last = Some((Instant::now(), level));
        level
    }
}

/// The time as the clock tells it, and for how long this PC has been awake: where
/// the first has gone on further than the second, the PC has slept.
pub(crate) fn clocks() -> (Duration, Duration) {
    let told = SystemTime::now().duration_since(UNIX_EPOCH);
    let mut awake = 0;
    // SAFETY: `awake` outlives the call.
    unsafe { QueryUnbiasedInterruptTime(&mut awake) };
    // In parts of 100 ns.
    (told.unwrap_or_default(), Duration::from_micros(awake / 10))
}

/// How it is now. It may wait.
fn ask() -> Option<i32> {
    #[cfg(test)]
    ASKED.fetch_add(1, Ordering::SeqCst);
    let mut hint = NL_NETWORK_CONNECTIVITY_HINT::default();
    // SAFETY: `hint` outlives the call.
    let told = unsafe { GetNetworkConnectivityHint(&mut hint) } == 0;
    told.then_some(hint.ConnectivityLevel)
}

/// Has Windows tell from here on, and asks how it is now: both once. `false` if it
/// does not tell.
fn watched() -> bool {
    *TOLD.get_or_init(|| {
        let mut handle: HANDLE = null_mut();
        // SAFETY: `changed` is there as long as the program is, and `handle` outlives
        // the call. It is not given back: Windows tells until the program ends.
        let tells = unsafe {
            NotifyNetworkConnectivityHintChange(Some(changed), null(), false, &mut handle)
        };
        if tells != 0 {
            tracing::warn!("Windows does not tell when the net is another");
            return false;
        }
        // Without these it is as it was: only the level is told.
        let mut addresses: HANDLE = null_mut();
        // SAFETY: as above.
        let _ = unsafe {
            let told = Some(address_changed as _);
            NotifyUnicastIpAddressChange(AF_UNSPEC, told, null(), false, &mut addresses)
        };
        if let Some(level) = ask() {
            // What it told meanwhile is newer.
            let order = Ordering::SeqCst;
            let _ = LEVEL.compare_exchange(NOT_TOLD, level, order, order);
        }
        true
    })
}

/// Another number each time the net of this PC has become another.
pub(crate) fn changes() -> watch::Receiver<u64> {
    CHANGES.subscribe()
}

/// Whether this PC is on no net at all. Only the first of these waits for Windows,
/// unless it does not tell of itself: then it is asked once in `LOOK`.
pub(crate) async fn offline() -> bool {
    let tells = match TOLD.get() {
        Some(tells) => *tells,
        None => spawn_blocking(watched).await.unwrap_or(false),
    };
    let level = match tells {
        true => LEVEL.load(Ordering::SeqCst),
        false => LOOKS.level(ask).await,
    };
    [
        NetworkConnectivityLevelHintNone,
        NetworkConnectivityLevelHintLocalAccess,
    ]
    .contains(&level)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Networking::WinSock::NetworkConnectivityLevelHintInternetAccess;

    #[tokio::test(start_paused = true)]
    async fn one_look_serves_all_who_ask_within_its_time() {
        use std::sync::atomic::AtomicUsize;
        static ASKS: AtomicUsize = AtomicUsize::new(0);
        let ask = || Some(ASKS.fetch_add(1, Ordering::SeqCst) as i32);
        let looks = Looks::default();
        let (one, two) = tokio::join!(looks.level(ask), looks.level(ask));
        assert_eq!((one, two), (0, 0));
        tokio::time::sleep(LOOK - Duration::from_millis(1)).await;
        assert_eq!(looks.level(ask).await, 0);
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert_eq!(looks.level(ask).await, 1);
        assert_eq!(ASKS.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn an_address_that_is_new_or_gone_tells_that_the_net_is_another() {
        use windows_sys::Win32::NetworkManagement::IpHelper::MibParameterNotification;
        // Not by what is told to all: others tell there at the same time.
        assert!(!is_new_or_gone(MibParameterNotification));
        assert!(is_new_or_gone(MibAddInstance) && is_new_or_gone(MibDeleteInstance));
        let changes = changes();
        // SAFETY: it looks at the kind alone.
        unsafe { address_changed(null(), null(), MibAddInstance) };
        assert!(changes.has_changed().unwrap());
        // So does the end of a sleep.
        let mut changes = self::changes();
        changes.mark_unchanged();
        // SAFETY: as above.
        unsafe { power_changed(null(), PBT_APMRESUMEAUTOMATIC, null()) };
        assert!(changes.has_changed().unwrap());
        let (told, awake) = clocks();
        assert!(!told.is_zero() && !awake.is_zero());
    }

    #[tokio::test]
    async fn windows_is_asked_once_and_tells_of_itself_from_then_on() {
        let mut changes = changes();
        for _ in 0..10 {
            offline().await;
        }
        assert_eq!(TOLD.get(), Some(&true));
        assert_eq!(ASKED.load(Ordering::SeqCst), 1);
        let real = LEVEL.load(Ordering::SeqCst);
        let tell = |level| {
            let hint = NL_NETWORK_CONNECTIVITY_HINT {
                ConnectivityLevel: level,
                ..Default::default()
            };
            // SAFETY: it reads what it is given, and nothing else.
            unsafe { changed(null(), hint) };
        };
        changes.mark_unchanged();
        for none in [
            NetworkConnectivityLevelHintNone,
            NetworkConnectivityLevelHintLocalAccess,
        ] {
            tell(none);
            assert!(offline().await);
            assert!(changes.has_changed().unwrap());
            changes.mark_unchanged();
        }
        tell(NetworkConnectivityLevelHintInternetAccess);
        assert!(!offline().await);
        assert!(changes.has_changed().unwrap());
        tell(real);
        assert_eq!(ASKED.load(Ordering::SeqCst), 1);
    }
}
