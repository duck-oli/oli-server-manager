//! Whether this PC is on a net. Windows is asked once, for all who want to know, and
//! tells of itself from then on whenever that is another.

use std::{
    ffi::c_void,
    ptr::{null, null_mut},
    sync::{
        LazyLock, OnceLock,
        atomic::{AtomicI32, Ordering},
    },
};

use tokio::{sync::watch, task::spawn_blocking};
use windows_sys::Win32::{
    Foundation::HANDLE,
    NetworkManagement::IpHelper::{
        GetNetworkConnectivityHint, NotifyNetworkConnectivityHintChange,
    },
    Networking::WinSock::{
        NL_NETWORK_CONNECTIVITY_HINT, NetworkConnectivityLevelHintLocalAccess,
        NetworkConnectivityLevelHintNone,
    },
};

/// No level of Windows': it has said nothing yet.
const NOT_TOLD: i32 = -1;

/// What Windows said last.
static LEVEL: AtomicI32 = AtomicI32::new(NOT_TOLD);
/// Another number each time it said something.
static CHANGES: LazyLock<watch::Sender<u64>> = LazyLock::new(|| watch::Sender::new(0));
/// Whether Windows tells of itself, once it was asked to.
static TOLD: OnceLock<bool> = OnceLock::new();
#[cfg(test)]
static ASKED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Called by Windows, on a thread of its own.
unsafe extern "system" fn changed(_: *const c_void, hint: NL_NETWORK_CONNECTIVITY_HINT) {
    LEVEL.store(hint.ConnectivityLevel, Ordering::SeqCst);
    CHANGES.send_modify(|times| *times += 1);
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
/// unless it does not tell of itself: then each asks, as before.
pub(crate) async fn offline() -> bool {
    let tells = match TOLD.get() {
        Some(tells) => *tells,
        None => spawn_blocking(watched).await.unwrap_or(false),
    };
    let level = match tells {
        true => LEVEL.load(Ordering::SeqCst),
        false => spawn_blocking(ask).await.ok().flatten().unwrap_or(NOT_TOLD),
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
