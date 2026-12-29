//! Signs in at the real services, by the browser of who runs it, to see that it works:
//!
//! ```sh
//! cargo run -p mcsm-launcher --example sign_in
//! ```
//!
//! It keeps the account in `target\sign-in-trial`, which it removes before and after,
//! and never comes near the launcher's own folder. It tells only what worked: no name,
//! no token and no address.

use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;
use std::{ffi::OsStr, fs, io, ptr};

use mcsm_launcher::account::{Account, Ends, Out};
use mcsm_launcher::paths::Paths;
use tokio_util::sync::CancellationToken;
use url::Url;
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};

#[tokio::main]
async fn main() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/sign-in-trial");
    if remove(&folder).is_err() {
        println!("the folder of an earlier trial cannot be removed: close what uses it");
        return;
    }
    let paths = Paths::under(&folder);
    if paths.make().is_ok() {
        trial(&paths).await;
    } else {
        println!("the folder of the trial cannot be made");
    }
    let removed = remove(&folder).is_ok();
    println!("the folder of the trial is removed: {}", yes(removed));
}

async fn trial(paths: &Paths) {
    println!("sign in in the browser, within five minutes");
    let account = Account::open(&paths.state, Ends::real());
    let cancel = CancellationToken::new();
    let open = |url: &Url| {
        if !browse(url) {
            println!("the browser cannot be opened");
            cancel.cancel();
        }
    };
    let player = match account.sign_in(open, &cancel).await {
        Ok(player) => player,
        Err(out) => {
            println!("signed in: no ({out:?})");
            return;
        }
    };
    println!("signed in: yes");
    println!("a name came: {}", yes(!player.name.is_empty()));

    // As after a new start: nothing is in memory, so the services are asked again.
    drop(account);
    let account = Account::open(&paths.state, Ends::real());
    match account.session().await {
        Ok(session) => {
            let same = session.player == player;
            println!("a second session without the browser: yes");
            println!("it is of the same player: {}", yes(same));
            println!(
                "what signs in the next time is kept: {}",
                yes(!session.unsaved)
            );
        }
        Err(out) => println!("a second session without the browser: no ({out:?})"),
    }

    let gone = account.sign_out().await.is_ok()
        && account.player().is_none()
        && matches!(account.session().await, Err(Out::NotSignedIn))
        && fs::read_dir(paths.state.join("account")).is_ok_and(|left| left.count() == 0)
        && Account::open(&paths.state, Ends::real()).player().is_none();
    println!("signing out left nothing: {}", yes(gone));
}

fn yes(is: bool) -> &'static str {
    if is { "yes" } else { "no" }
}

fn remove(folder: &Path) -> io::Result<()> {
    match fs::remove_dir_all(folder) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Hands the address to the user's browser.
fn browse(url: &Url) -> bool {
    let wide = |text: &str| -> Vec<u16> { OsStr::new(text).encode_wide().chain([0]).collect() };
    let (verb, address) = (wide("open"), wide(url.as_str()));
    // SAFETY: both strings end in a zero and outlive the call, and a start of COM that
    // worked is ended once, on the same thread.
    unsafe {
        let com = CoInitializeEx(
            ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        );
        let opened = ShellExecuteW(
            ptr::null_mut(),
            verb.as_ptr(),
            address.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        );
        if com >= 0 {
            CoUninitialize();
        }
        // Above 32 is what worked, for reasons of history.
        opened as usize > 32
    }
}
