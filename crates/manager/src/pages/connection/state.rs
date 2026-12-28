//! What the page says, by what is known: a claim is made only of what was
//! really found, and of a server that is on.

use std::time::SystemTime;

use mcsm_core::{
    people::whitelist_by_default,
    reach::{Answer, Astray, Checked, Proto, Wall, What},
    run::RunState,
};
use mcsm_ui::Dot;

use crate::{backend::Connection, pages::subject};

/// What can be known of the server now.
pub(super) struct Now<'a> {
    pub connection: &'a Connection,
    pub state: Option<&'a RunState>,
    /// Whether it is on, so that it can be asked about.
    pub on: bool,
    pub checking: bool,
    /// The seconds until it is asked once more.
    pub waits: Option<u64>,
}

pub(super) const ONLY_HERE: &str = "server-ip 때문에 이 PC에서만 접속됩니다";
pub(super) const HOME_MOVED: &str =
    "이 PC의 주소가 바뀌었습니다. 공유기의 포트포워딩도 고쳐야 합니다";

/// What is said of a domain that does not lead here.
pub(crate) fn words_of_astray(astray: Astray) -> &'static str {
    match astray {
        Astray::Elsewhere => "도메인이 다른 주소를 가리킵니다",
        Astray::Unfound => "도메인의 주소를 찾지 못했습니다",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Headline {
    Checking,
    /// The address of the home changed since friends were told.
    Moved,
    /// This PC has another address at home than when friends could last
    /// connect, so what was found then no longer holds.
    HomeMoved,
    /// The server is for this PC alone by its settings, which what was found
    /// before does not know of.
    HereOnly,
    /// The server cannot be asked about, and why.
    NotOn(&'static str),
    Never,
    Open,
    Closed,
    /// The services did not say, which is not "no".
    Unknown,
}

impl Headline {
    pub(super) fn dot(self) -> Option<Dot> {
        match self {
            Headline::Checking
            | Headline::Moved
            | Headline::HomeMoved
            | Headline::HereOnly
            | Headline::Unknown => Some(Dot::Wait),
            Headline::Open => Some(Dot::Run),
            Headline::Closed => Some(Dot::Fail),
            Headline::NotOn(_) | Headline::Never => None,
        }
    }

    pub(super) fn words(self) -> &'static str {
        match self {
            Headline::Checking => "확인하는 중",
            Headline::Moved => "접속 주소가 바뀌었습니다",
            Headline::HomeMoved => HOME_MOVED,
            Headline::HereOnly => ONLY_HERE,
            Headline::NotOn(why) => why,
            Headline::Never => "밖에서 접속되는지 아직 확인하지 않았습니다",
            Headline::Open => "밖에서 접속됩니다",
            Headline::Closed => "밖에서 접속되지 않습니다",
            Headline::Unknown => "확인하지 못했습니다",
        }
    }

    /// Whether it is a result, and so has a time.
    pub(super) fn is_a_result(self) -> bool {
        matches!(self, Headline::Open | Headline::Closed)
    }
}

impl Now<'_> {
    pub(super) fn server_port(&self) -> u16 {
        let first = self.connection.ports.first();
        first.map_or(25565, |port| port.number)
    }

    /// The last check, if it is of what would be asked about now.
    fn checked(&self) -> Option<&Checked> {
        self.connection.kept.checked(self.server_port())
    }

    pub(super) fn headline(&self) -> Headline {
        if self.checking {
            return Headline::Checking;
        }
        // The address friends have is the old one, until a check made since
        // found the server open.
        let open_since = |since| {
            self.checked()
                .is_some_and(|checked| checked.java == Answer::Open && checked.at >= since)
        };
        if let Some(since) = self.connection.kept.moved
            && !open_since(since)
        {
            return Headline::Moved;
        }
        if !self.on {
            return Headline::NotOn(match self.state {
                Some(RunState::Starting { .. }) => "서버가 켜지면 확인할 수 있습니다",
                Some(RunState::Stopping { .. }) => "서버를 끄는 중입니다",
                Some(RunState::Unknown) => "확인하고 있습니다",
                _ => "서버를 켜면 확인할 수 있습니다",
            });
        }
        if let Some(undone) = self.undone() {
            return undone;
        }
        match self.checked().map(|checked| checked.java) {
            None => Headline::Never,
            Some(Answer::Open) => Headline::Open,
            Some(Answer::Closed) => Headline::Closed,
            Some(Answer::Unknown) => Headline::Unknown,
        }
    }

    pub(super) fn when(&self, now: SystemTime) -> Option<String> {
        self.headline()
            .is_a_result()
            .then(|| self.checked().map(|checked| ago(checked.at, now)))
            .flatten()
    }

    /// Why a domain does not lead here, as the last check found it.
    pub(super) fn astray(&self) -> Option<&'static str> {
        let kept = &self.connection.kept;
        if self.checking || kept.domain.is_none() || self.checked().is_none() {
            return None;
        }
        kept.astray.map(words_of_astray)
    }

    /// Whether this PC has another address at home than when friends could last
    /// connect, which the router does not know of.
    pub(super) fn moved_at_home(&self) -> bool {
        self.connection.kept.moved_at_home(self.connection.lan)
    }

    /// What has undone since that friends could connect by the last check.
    fn undone(&self) -> Option<Headline> {
        let open = |checked: &Checked| checked.java == Answer::Open;
        if !self.checked().is_some_and(open) {
            return None;
        }
        if self.connection.says.only_here {
            return Some(Headline::HereOnly);
        }
        self.moved_at_home().then_some(Headline::HomeMoved)
    }

    /// Whether whoever has the address can come in, by the settings; the words
    /// for it. Only of a server that was found to be reachable.
    pub(super) fn anyone(&self, game: &str) -> Option<&'static str> {
        let says = &self.connection.says;
        let listed = says
            .whitelist_on
            .unwrap_or_else(|| whitelist_by_default(game));
        if listed || self.headline() != Headline::Open {
            return None;
        }
        Some(match says.online_mode {
            true => "지금은 누구나 접속할 수 있습니다",
            false => "정품이 아닌 계정도 누구나 접속할 수 있습니다",
        })
    }

    /// Whether what may be in the way is shown: where it is not reachable, and
    /// where the settings keep the check from saying.
    pub(super) fn shows_why(&self) -> bool {
        match self.headline() {
            Headline::Closed => true,
            Headline::Unknown => !self.connection.says.answers,
            _ => false,
        }
    }

    /// The words of the router, where nothing before it is in the way. It is
    /// a guess, and said as one.
    pub(super) fn router(&self) -> Option<String> {
        let says = &self.connection.says;
        if self.headline() != Headline::Closed || says.only_here || !says.answers {
            return None;
        }
        // Nor the firewall, now or when it was asked, nor a domain that does
        // not lead here.
        let blocks = matches!(self.connection.wall, Some(Wall::Blocked { .. }));
        if blocks || self.connection.kept.explained() {
            return None;
        }
        let port = self.connection.kept.asked_port(self.server_port());
        Some(format!(
            "TCP {port}{} 열려 있지 않은 것 같습니다",
            subject(port)
        ))
    }

    /// What is known of the port `ix` of the list, and whether it is a warning.
    pub(super) fn port_said(&self, ix: usize) -> Option<(String, bool)> {
        let connection = self.connection;
        let port = connection.ports.get(ix)?;
        if let Some(Some(name)) = connection.taken.get(ix) {
            let quoted = format!("'{name}'");
            return Some((format!("{quoted}{} 쓰는 중", subject(&quoted)), true));
        }
        if !port.open {
            return Some(("열지 않음".to_string(), false));
        }
        let checked = self.checked()?;
        // A changed address does not close what the router let through, so the
        // ports keep what was found of them.
        if !self.on || self.checking || self.undone().is_some() {
            return None;
        }
        let answer = match port.what {
            What::Server if ix == 0 => Some(checked.java),
            What::Geyser if port.proto == Proto::Udp && connection.bedrock == Some(port.number) => {
                checked.bedrock
            }
            _ => None,
        };
        let said = match answer {
            Some(Answer::Open) => "열림",
            // A "no" that something else explains says nothing of the port.
            Some(Answer::Closed) if !connection.kept.explained() && !connection.says.only_here => {
                "닫힘"
            }
            _ => "확인할 수 없음",
        };
        Some((said.to_string(), false))
    }
}

/// How long ago a check was.
fn ago(at: SystemTime, now: SystemTime) -> String {
    let seconds = now.duration_since(at).unwrap_or_default().as_secs();
    match seconds {
        0..10 => "방금 확인".to_string(),
        10..60 => format!("{seconds}초 전 확인"),
        60..3600 => format!("{}분 전 확인", seconds / 60),
        3600..86400 => format!("{}시간 전 확인", seconds / 3600),
        _ => format!("{}일 전 확인", seconds / 86400),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_time_is_said_in_the_largest_whole_part() {
        let now = SystemTime::now();
        for (seconds, said) in [
            (0, "방금 확인"),
            (9, "방금 확인"),
            (10, "10초 전 확인"),
            (59, "59초 전 확인"),
            (60, "1분 전 확인"),
            (3599, "59분 전 확인"),
            (3600, "1시간 전 확인"),
            (86_400 * 3, "3일 전 확인"),
        ] {
            let at = now - Duration::from_secs(seconds);
            assert_eq!(ago(at, now), said, "{seconds}");
        }
        // A clock that was set back.
        assert_eq!(ago(now + Duration::from_secs(60), now), "방금 확인");
    }
}
