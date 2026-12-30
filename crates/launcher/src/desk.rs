//! What the screens ask for. [`crate::work::Work`] does it, `--demo` and tests only
//! show what would come of it.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use mcsm_core::{content::modrinth::Found, layout::LayoutChange};
use mcsm_link::{Invite, Place};
use mcsm_ui::{find::Finds, web::Downloads};
use tokio::sync::watch;

use crate::{
    Result,
    line::{Act, Big},
    own::At,
    shown::{Consent, Id, Shown},
};

/// What came of another folder for a game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moved {
    /// It is none a game can be put into.
    No,
    /// Nothing can be written to it.
    Closed,
    Done,
    /// And what is in the folder of before stays there.
    LeftSome,
}

/// The folder of a game as the friend is asked about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub folder: PathBuf,
    /// The friend chose it, so it is told as it is.
    pub chosen: bool,
    pub there: OnDisk,
}

/// What is at the path of a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnDisk {
    /// A folder, and which one, whatever comes to its path later.
    Folder(Mark),
    /// No folder: nothing, a file or a link.
    Nothing,
    /// It cannot be told.
    Unread,
}

/// The volume of a folder, its number there and when it was made.
pub type Mark = (u32, u64, u64);

/// Nothing here waits, but for what is `async`, and that runs whoever awaits it.
#[async_trait]
pub trait Desk: Finds + Downloads + Send + Sync + 'static {
    fn shown(&self) -> watch::Receiver<Shown>;

    /// The page of the server is seen: its files are looked at.
    fn look(&self, id: &Id);
    /// No page of a server is seen any more: nothing is asked or looked at for one. The
    /// window itself is gone if `closed`.
    fn leave(&self, closed: bool);
    /// The big button is pressed while it was `big`. Nothing is done if it is another by
    /// now, or if [`Big::Get`] would now agree to something else than was shown.
    fn press(&self, id: &Id, big: Big, agreed: Option<&Consent>);
    /// A button of the line is pressed.
    fn act(&self, id: &Id, act: &Act);
    /// The same for a button that is of the account and of no server, as in the settings.
    fn act_on_account(&self, act: &Act);
    /// Looks once more for this manager, where there is no server to ask it for.
    fn reach_again(&self, host: [u8; 32]);
    /// The window is opened or brought to the front: a manager that is not reached
    /// is looked for now.
    fn window_shown(&self) {}
    /// Whether the window is in front, and so seen: not behind another, made small or
    /// gone to the notification area.
    fn fronted(&self, _: bool) {}
    /// Ends what is done now, unless the game is there already.
    fn cancel(&self);

    /// Puts in a file the friend downloaded: this one, or else the one that came.
    fn put_in(&self, id: &Id, file: Option<PathBuf>);
    /// Turns something on or off that the game may be without.
    fn turn(&self, id: &Id, place: Place, name: &str, on: bool);

    /// Turns something of the friend's own on or off.
    fn turn_mine(&self, id: &Id, at: &At, on: bool);
    /// Turns all of the friend's own on or off at once. Each stays as it is in itself.
    fn turn_all(&self, id: &Id, place: Place, on: bool);
    /// Puts in files of the friend's own. Tells which of them were, and the number by
    /// which that can be taken back.
    async fn put_mine(
        &self,
        id: &Id,
        place: Place,
        files: Vec<PathBuf>,
    ) -> (Vec<PathBuf>, Option<u64>);
    /// Puts in what was found on Modrinth, with what it needs.
    fn put_found(&self, id: &Id, place: Place, hit: &Found);
    /// Sends a file of the friend's own to the Recycle Bin.
    fn take_out_mine(&self, id: &Id, at: &At);
    /// Takes back what was told with this number, and tells whether that was done. The
    /// second time nothing is.
    async fn take_back(&self, number: u64) -> bool;

    /// `None` for what the manager recommends.
    fn set_memory(&self, id: &Id, mb: Option<u32>);
    fn set_jvm(&self, id: &Id, options: Option<String>);
    async fn set_folder(&self, id: &Id, folder: PathBuf) -> Moved;
    /// Opens this folder of its game, and no other: it is looked whether it is the one
    /// still, and is there.
    fn open_folder(&self, id: &Id, folder: &Path);
    /// Opens the one folder of the launcher, where the game files are.
    fn open_place(&self) {}
    /// Looks whether the folder of its game is there, for [`crate::shown::Of::there`].
    fn look_for_folder(&self, id: &Id);
    /// The folder of its game as it is now, for the question whether it goes.
    async fn see_folder(&self, id: &Id) -> Seen;
    /// Takes the server out of the list. `bin` is the folder of its game that the friend
    /// was asked about, to go to the Recycle Bin: if it is another by then, nothing goes
    /// and [`Shown::asks_anew`] has them asked again. `false` where nothing is done, as
    /// something goes on for it.
    fn take_out(&self, id: &Id, bin: Option<Seen>) -> bool;
    fn put_back(&self, id: &Id);

    /// Puts the servers and folders of the rail in another order.
    fn change_order(&self, change: LayoutChange);

    async fn add(&self, invite: Invite) -> Result<()>;
    /// The same for a link that the friend has not agreed to: only if its manager is in the
    /// list. `false` if it is not, and then nothing is done.
    async fn add_known(&self, invite: Invite) -> Result<bool>;
    /// What the last game said, for the friend to read and to pass on.
    async fn log(&self, id: &Id) -> String;
    /// The part of it that is passed on. Empty where there is none.
    async fn log_to_send(&self, id: &Id) -> String;

    fn sign_in(&self);
    fn stop_sign_in(&self);
    fn sign_out(&self);

    fn look_for_update(&self);
    fn update(&self);
    /// Gives up the update that is fetched or waits. It can be had again.
    fn stop_update(&self);

    /// What was fetched has been seen, and is told no longer.
    fn saw_fetched(&self);
    /// The notice that the launcher stays was given.
    fn told_tray(&self);
}
