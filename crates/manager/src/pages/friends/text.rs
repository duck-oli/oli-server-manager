//! The words of the page of the launcher, and what each line of its list says.

use mcsm_core::friends::{Added, AddedFrom, NotSent, OfWhat, Unsent};
use mcsm_link::{File, Modpack, Place, Source};
use mcsm_ui::bar::format_file_size;

use crate::{
    link::chosen::{Choices, Sent},
    pages::subject,
};

/// From this PC.
const FROM_PC: &str = "내 PC에서 보냄";
/// CurseForge lets no program hand its files on.
pub(super) const BY_THEMSELVES: &str = "친구가 직접 받아야 합니다";

pub(super) const fn name(place: Place) -> &'static str {
    match place {
        Place::Mod => "모드",
        Place::ResourcePack => "리소스팩",
        Place::Shader => "셰이더",
    }
}

/// Where Modrinth keeps what goes into `place`.
pub(super) const fn section(place: Place) -> &'static str {
    match place {
        Place::Mod => "mod",
        Place::ResourcePack => "resourcepack",
        Place::Shader => "shader",
    }
}

pub(super) fn none_of(place: Place) -> String {
    let name = name(place);
    format!("{name}{} 없습니다", subject(name))
}

/// Where a file of a list comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Came {
    Pc,
    /// With the project's id, by which its page at Modrinth is found.
    Modrinth(String),
    Web,
}

impl Came {
    fn of(from: &Source) -> Came {
        match from {
            Source::Host => Came::Pc,
            Source::Modrinth { project, .. } => Came::Modrinth(project.clone()),
            Source::Web { .. } => Came::Web,
        }
    }

    fn words(&self) -> &'static str {
        match self {
            Came::Pc => FROM_PC,
            Came::Modrinth(_) => "Modrinth",
            Came::Web => BY_THEMSELVES,
        }
    }
}

/// One line of the list: a file friends get.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Row {
    /// The file's name, which it is known by.
    pub(super) name: String,
    pub(super) title: String,
    number: Option<String>,
    pub(super) from: Came,
    /// Whether it is as it is now only until the server next starts.
    next_start: bool,
    /// For what is for friends only: whether their game may not be without it.
    pub(super) own: Option<bool>,
    /// Why friends do not get it, if they do not.
    pub(super) unsent: Option<NotSent>,
}

impl Row {
    /// What stands below the name.
    pub(super) fn under(&self) -> String {
        let mut said = Vec::new();
        said.extend(self.number.clone());
        said.push(match self.unsent {
            Some(NotSent::OnServer) => "서버에 이미 있습니다".to_string(),
            Some(NotSent::Gone) => "파일이 없습니다".to_string(),
            Some(NotSent::NameTaken) => "같은 이름의 파일이 서버에 있습니다".to_string(),
            Some(NotSent::TooLarge) => "너무 커서 보내지 못합니다".to_string(),
            Some(NotSent::TooMany) => "파일이 너무 많아 보내지 못합니다".to_string(),
            Some(NotSent::BadName) => "파일 이름 때문에 보내지 못합니다".to_string(),
            Some(NotSent::PackGone) => "모드팩 파일이 없습니다".to_string(),
            Some(NotSent::LeftModrinth) => "Modrinth에 더 이상 없습니다".to_string(),
            None => self.from.words().to_string(),
        });
        if self.next_start {
            said.push("다음에 켤 때 바뀜".to_string());
        }
        said.join(", ")
    }

    fn server(title: &str, name: &str, number: &Option<String>, from: &Source, next: bool) -> Row {
        let from = Came::of(from);
        Row {
            name: name.to_string(),
            title: title.to_string(),
            number: number.clone(),
            from,
            next_start: next,
            own: None,
            unsent: None,
        }
    }

    /// One of the server that is not on the list.
    fn left_out(one: &Unsent) -> Row {
        Row {
            name: one.name.clone(),
            title: one.title.clone(),
            number: None,
            from: Came::Pc,
            next_start: false,
            own: None,
            unsent: Some(one.why),
        }
    }

    /// `sent` is the file on the list that is this one, `unsent` why there is
    /// none.
    fn own(one: &Added, sent: Option<&File>, unsent: Option<NotSent>) -> Row {
        let from = match (sent, &one.from) {
            (Some(file), _) => Came::of(&file.from),
            (None, AddedFrom::Host { .. }) => Came::Pc,
            (None, AddedFrom::Modrinth { project, .. }) => Came::Modrinth(project.clone()),
            (None, AddedFrom::Web { .. }) => Came::Web,
        };
        Row {
            name: one.name.clone(),
            title: one.title.clone(),
            number: one.number.clone(),
            from,
            next_start: false,
            own: Some(one.must),
            unsent,
        }
    }
}

/// Why a file that was chosen is not on the list.
fn why_not(sent: &Sent, one: &Added) -> Option<NotSent> {
    let is = |other: &&Unsent| {
        (other.of, other.place, &other.name) == (OfWhat::Own, one.place, &one.name)
            && other.sha512 == one.sha512.0
    };
    sent.unsent.iter().find(is).map(|other| other.why)
}

/// The same of one that comes with the server and is on the list. Another of its name can
/// be one that is not, and the same bytes can be there as another file.
fn listed_and_lost(
    sent: &Sent,
    of: OfWhat,
    place: Place,
    name: &str,
    sha512: [u8; 64],
) -> Option<NotSent> {
    let is = |one: &&Unsent| {
        (one.of, one.place, one.name.as_str()) == (of, place, name)
            && one.sha512 == sha512
            && one.why.is_listed()
    };
    sent.unsent.iter().find(is).map(|one| one.why)
}

/// The lines of a tab: what comes with the server, then what is for friends only.
pub(super) fn rows(choices: &Choices, sent: &Sent, place: Place) -> (Vec<Row>, Vec<Row>) {
    let own: Vec<(&Added, Option<NotSent>)> = choices
        .own
        .iter()
        .filter(|one| one.place == place)
        .map(|one| (one, why_not(sent, one)))
        .collect();
    // A file of the list that is one of those chosen stands among them.
    let chosen = |file: &File| {
        own.iter()
            .any(|(one, why)| why.is_none_or(NotSent::is_listed) && one.sha512.0 == file.sha512)
    };
    let pack = &sent.pack;
    // The modpack comes first, which is where most of the mods are.
    let modpack = pack.modpack.iter().filter(|_| place == Place::Mod);
    let modpack = modpack.map(|pack| {
        let title = &pack.title;
        Row {
            unsent: listed_and_lost(sent, OfWhat::Modpack, Place::Mod, title, pack.sha512),
            ..Row::server(title, title, &pack.number, &pack.from, false)
        }
    });
    let files = pack.files.iter();
    let files = files.filter(|file| file.place == place && !chosen(file));
    let files = files.map(|file| {
        let next = place == Place::Mod && sent.next_start.contains(&file.name.to_lowercase());
        Row {
            unsent: listed_and_lost(sent, OfWhat::Server, file.place, &file.name, file.sha512),
            ..Row::server(&file.title, &file.name, &file.number, &file.from, next)
        }
    });
    // What is lacking stands before the rest, as it is what the owner can mend.
    let lacking = |of| {
        let unsent = sent.unsent.iter();
        unsent
            .filter(move |one| one.of == of && one.place == place && !one.why.is_listed())
            .map(Row::left_out)
    };
    let modpack = lacking(OfWhat::Modpack).chain(modpack);
    let server = modpack.chain(lacking(OfWhat::Server)).chain(files);
    let server = server.collect();
    let own = own.into_iter().map(|(one, why)| {
        let listed = |file: &&File| file.place == place && file.sha512 == one.sha512.0;
        let on_list = why.is_none_or(NotSent::is_listed);
        let file = on_list.then(|| pack.files.iter().find(listed));
        Row::own(one, file.flatten(), why)
    });
    (server, own.collect())
}

/// What the tab counts: what is sent.
pub(super) fn count(sent: &Sent, place: Place) -> usize {
    let pack = &sent.pack;
    let files = pack.files.iter().filter(|file| file.place == place);
    let modpack = place == Place::Mod && pack.modpack.is_some();
    files.count() + usize::from(modpack)
}

/// The two ends of the line below the list: what a friend gets now, and how much
/// of it comes from this PC.
pub(super) fn sum(sent: &Sent) -> (String, String) {
    let pack = &sent.pack;
    let modpack = pack
        .modpack
        .iter()
        .map(|Modpack { size, from, .. }| (*size, from));
    let files = pack.files.iter().map(|file| (file.size, &file.from));
    let (mut sent, mut bytes, mut by_themselves, mut here) = (0_usize, 0_u64, 0_usize, 0_u64);
    for (size, from) in modpack.chain(files) {
        match from {
            Source::Web { .. } => by_themselves += 1,
            other => {
                sent += 1;
                bytes = bytes.saturating_add(size);
                if matches!(other, Source::Host) {
                    here = here.saturating_add(size);
                }
            }
        }
    }
    let mut now = format!("친구가 받는 파일 {sent}개, {}", said_size(bytes));
    if by_themselves > 0 {
        now.push_str(&format!(", 직접 받는 파일 {by_themselves}개"));
    }
    (now, format!("{FROM_PC} {}", said_size(here)))
}

/// A size as the line below the list says it: a whole number is said as one.
fn said_size(bytes: u64) -> String {
    format_file_size(bytes).replace(".0 ", " ")
}

/// What is said once the link is copied: how many servers it shows, or that the
/// one on the screen is not among them.
pub(super) fn copied(shown_here: bool, servers: usize) -> String {
    match !shown_here && servers < 2 {
        true => "초대 링크를 복사했습니다. 이 서버는 보이지 않습니다".to_string(),
        false => format!("초대 링크를 복사했습니다. 서버 {servers}개가 보입니다"),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use mcsm_link::Pack;

    use super::*;

    fn sent(files: Vec<File>) -> Sent {
        let pack = Pack {
            list: 1,
            memory_mb: 6144,
            jvm: Vec::new(),
            modpack: None,
            files,
            left_out: 0,
            left_out_needed: false,
            needed_out: 0,
            unread_out: 0,
        };
        Sent {
            pack,
            next_start: HashSet::new(),
            unsent: Vec::new(),
        }
    }

    fn file(name: &str, size: u64, from: Source) -> File {
        File {
            place: Place::Mod,
            name: name.to_string(),
            title: name.to_string(),
            number: None,
            size,
            sha512: [name.len() as u8; 64],
            must: true,
            from,
        }
    }

    #[test]
    fn the_line_below_counts_what_is_sent_and_what_friends_take_themselves() {
        let web = Source::Web {
            page: "https://www.curseforge.com/x".to_string(),
        };
        let files = vec![
            file("a.jar", 2 * 1024 * 1024, Source::Host),
            file("bb.jar", 3 * 1024 * 1024, web),
        ];
        let (now, here) = sum(&sent(files));
        assert_eq!(now, "친구가 받는 파일 1개, 2 MB, 직접 받는 파일 1개");
        assert_eq!(here, "내 PC에서 보냄 2 MB");
    }

    #[test]
    fn a_part_of_a_megabyte_is_said_and_a_whole_one_has_no_point() {
        let (now, here) = sum(&sent(vec![file("a.jar", 5 << 19, Source::Host)]));
        assert_eq!(now, "친구가 받는 파일 1개, 2.5 MB");
        assert_eq!(here, "내 PC에서 보냄 2.5 MB");
    }

    #[test]
    fn a_hidden_server_is_not_said_to_be_seen() {
        assert_eq!(
            copied(false, 1),
            "초대 링크를 복사했습니다. 이 서버는 보이지 않습니다"
        );
        assert_eq!(
            copied(true, 2),
            "초대 링크를 복사했습니다. 서버 2개가 보입니다"
        );
        assert_eq!(
            copied(false, 3),
            "초대 링크를 복사했습니다. 서버 3개가 보입니다"
        );
    }

    #[test]
    fn nothing_of_a_kind_is_said_of_that_kind() {
        assert_eq!(none_of(Place::Mod), "모드가 없습니다");
        assert_eq!(none_of(Place::ResourcePack), "리소스팩이 없습니다");
        assert_eq!(none_of(Place::Shader), "셰이더가 없습니다");
    }

    /// The same bytes can be there as more than one file, from more than one address.
    #[test]
    fn what_modrinth_has_no_more_is_said_of_that_file_alone() {
        let names = ["here.jar", "gone.jar"];
        let mut sent = sent(names.map(|name| file(name, 1, Source::Host)).to_vec());
        assert_eq!(sent.pack.files[0].sha512, sent.pack.files[1].sha512);
        sent.unsent.push(Unsent {
            of: OfWhat::Server,
            place: Place::Mod,
            name: "gone.jar".to_string(),
            title: "gone.jar".to_string(),
            sha512: sent.pack.files[1].sha512,
            why: NotSent::LeftModrinth,
        });
        let choices = Choices {
            shown: true,
            own: Vec::new(),
            defaults: Default::default(),
            loader: None,
            way: Default::default(),
        };
        let (rows, _) = rows(&choices, &sent, Place::Mod);
        let said: Vec<bool> = rows.iter().map(|row| row.unsent.is_some()).collect();
        assert_eq!(said, [false, true]);
    }
}
