//! What a server will say to a player who comes, as far as its files tell it
//! beforehand. The server still decides.

use std::path::Path;

use uuid::Uuid;

use super::lists::{self, List, Lists};
use super::who::{Numbers, offline_uuid};
use super::{Account, whitelist_by_default};
use crate::Result;

/// How one stands with a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// The whitelist is off, or they are on it, or an operator.
    Let,
    Banned,
    /// The whitelist is on and they are not on it.
    NotListed,
    /// A list that would say cannot be read.
    Unknown,
}

/// The lists of one server, read once for all who are asked about.
pub struct Gate {
    lists: Lists,
    whitelist: bool,
    /// Whether the server makes the number of a player of their name.
    by_name: bool,
}

impl Gate {
    /// Reads the files of the server in `server_dir`, which runs the game `game`.
    pub fn read(server_dir: &Path, game: &str) -> Result<Gate> {
        let lists = lists::read(server_dir)?;
        let by_name = Numbers::of(server_dir, lists.online_mode) == Numbers::FromNames;
        let whitelist = lists
            .whitelist_on
            .unwrap_or_else(|| whitelist_by_default(game));
        Ok(Gate {
            lists,
            whitelist,
            by_name,
        })
    }

    /// Whether whoever comes is let in without being on the whitelist.
    pub fn whitelist_off(&self) -> bool {
        !self.whitelist
    }

    /// The number the server would know the player by, whose account is of
    /// `account`.
    pub fn number(&self, name: &str, account: Uuid) -> Uuid {
        match self.by_name {
            true => offline_uuid(name),
            false => account,
        }
    }

    pub fn standing(&self, name: &str, account: Uuid) -> Standing {
        // The server goes by the number, whatever name a list has for it.
        let uuid = self.number(name, account);
        let on = |who: &Account| who.uuid == uuid;
        let unread = |list| self.lists.unread.contains(&list);
        if self.lists.banned.iter().any(|ban| on(&ban.who)) {
            return Standing::Banned;
        }
        if unread(List::Banned) {
            return Standing::Unknown;
        }
        let op = self.lists.ops.iter().any(|op| on(&op.who));
        if !self.whitelist || op || self.lists.whitelist.iter().any(on) {
            return Standing::Let;
        }
        match unread(List::Whitelist) || unread(List::Ops) {
            true => Standing::Unknown,
            false => Standing::NotListed,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::people::offline_uuid;

    const STEVE: Uuid = Uuid::from_u128(0x1111_1111_1111_4111_8111_1111_1111_1111);
    const ALEX: Uuid = Uuid::from_u128(0x2222_2222_2222_4222_8222_2222_2222_2222);

    fn entry(name: &str, uuid: Uuid) -> String {
        format!(r#"{{"uuid":"{uuid}","name":"{name}","level":4}}"#)
    }

    /// A server with these settings and lists.
    fn server(properties: &str, lists: &[(&str, String)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("server.properties"), properties).unwrap();
        for (file, content) in lists {
            fs::write(dir.path().join(file), content).unwrap();
        }
        dir
    }

    fn listed(file: &'static str, name: &str, uuid: Uuid) -> (&'static str, String) {
        (file, format!("[{}]", entry(name, uuid)))
    }

    fn standing(dir: &tempfile::TempDir, name: &str, uuid: Uuid) -> Standing {
        Gate::read(dir.path(), "1.21.1")
            .unwrap()
            .standing(name, uuid)
    }

    #[test]
    fn with_the_whitelist_on_those_on_it_and_operators_are_let_in() {
        let dir = server(
            "white-list=true\n",
            &[
                listed("whitelist.json", "Steve", STEVE),
                listed("ops.json", "Alex", ALEX),
            ],
        );
        assert_eq!(standing(&dir, "Steve", STEVE), Standing::Let);
        // The server goes by the number, also after a change of name.
        assert_eq!(standing(&dir, "Stefan", STEVE), Standing::Let);
        assert_eq!(standing(&dir, "Alex", ALEX), Standing::Let);
        let other = Uuid::from_u128(7);
        assert_eq!(standing(&dir, "Steve", other), Standing::NotListed);
    }

    #[test]
    fn a_banned_one_is_not_let_in_whatever_else_says() {
        for on in ["true", "false"] {
            let dir = server(
                &format!("white-list={on}\n"),
                &[
                    listed("whitelist.json", "Steve", STEVE),
                    listed("ops.json", "Steve", STEVE),
                    listed("banned-players.json", "Steve", STEVE),
                ],
            );
            assert_eq!(standing(&dir, "Steve", STEVE), Standing::Banned);
        }
    }

    #[test]
    fn with_the_whitelist_off_anyone_is_let_in() {
        let dir = server("white-list=false\n", &[]);
        assert_eq!(standing(&dir, "Steve", STEVE), Standing::Let);
    }

    #[test]
    fn without_a_word_on_the_whitelist_the_version_says_how_it_is() {
        let dir = server("motd=hi\n", &[]);
        let at = |game| Gate::read(dir.path(), game).unwrap();
        assert_eq!(at("1.21.1").standing("Steve", STEVE), Standing::Let);
        assert_eq!(at("26.3").standing("Steve", STEVE), Standing::NotListed);
    }

    #[test]
    fn a_list_that_cannot_be_read_says_nothing() {
        let broken = |file: &'static str| (file, "{".to_string());
        // Whether they are on it or an operator is not known.
        for file in ["whitelist.json", "ops.json"] {
            let dir = server("white-list=true\n", &[broken(file)]);
            assert_eq!(standing(&dir, "Steve", STEVE), Standing::Unknown, "{file}");
        }
        // Nor whether they are banned.
        let dir = server("white-list=false\n", &[broken("banned-players.json")]);
        assert_eq!(standing(&dir, "Steve", STEVE), Standing::Unknown);
        // Where another list says it already, it counts.
        let dir = server(
            "white-list=true\n",
            &[listed("whitelist.json", "Steve", STEVE), broken("ops.json")],
        );
        assert_eq!(standing(&dir, "Steve", STEVE), Standing::Let);
    }

    #[test]
    fn without_accounts_the_number_is_that_of_the_name() {
        let offline = offline_uuid("Steve");
        let dir = server(
            "white-list=true\nonline-mode=false\n",
            &[listed("whitelist.json", "Steve", offline)],
        );
        let gate = Gate::read(dir.path(), "1.21.1").unwrap();
        assert_eq!(gate.number("Steve", STEVE), offline);
        assert_eq!(gate.standing("Steve", STEVE), Standing::Let);
        assert_eq!(gate.standing("Alex", STEVE), Standing::NotListed);
    }

    #[test]
    fn whoever_has_the_link_may_join_where_the_whitelist_is_off() {
        let off = |properties: &str, game| {
            let dir = server(properties, &[]);
            Gate::read(dir.path(), game).unwrap().whitelist_off()
        };
        assert!(off("white-list=false\n", "26.3"));
        assert!(!off("white-list=true\n", "1.21.1"));
        // Without a word of it, as the version of the game does it.
        assert!(off("motd=hi\n", "1.21.1"));
        assert!(!off("motd=hi\n", "26.3"));
    }
}
