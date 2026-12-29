//! The words of the page of the launcher, and what each line of its list says.

use mcsm_core::friends::{Added, AddedFrom};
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
}

impl Row {
    /// What stands below the name.
    pub(super) fn under(&self) -> String {
        let mut said = Vec::new();
        said.extend(self.number.clone());
        said.push(self.from.words().to_string());
        if self.next_start {
            said.push("다음에 켤 때 바뀜".to_string());
        }
        said.join(", ")
    }

    fn server(title: &str, name: &str, number: &Option<String>, from: &Source, next: bool) -> Row {
        let from = match from {
            Source::Host => Came::Pc,
            Source::Modrinth { project, .. } => Came::Modrinth(project.clone()),
            Source::Web { .. } => Came::Web,
        };
        Row {
            name: name.to_string(),
            title: title.to_string(),
            number: number.clone(),
            from,
            next_start: next,
            own: None,
        }
    }

    fn own(one: &Added) -> Row {
        let from = match &one.from {
            AddedFrom::Host { .. } => Came::Pc,
            AddedFrom::Modrinth { project, .. } => Came::Modrinth(project.clone()),
            AddedFrom::Web { .. } => Came::Web,
        };
        Row {
            name: one.name.clone(),
            title: one.title.clone(),
            number: one.number.clone(),
            from,
            next_start: false,
            own: Some(one.must),
        }
    }
}

/// The lines of a tab: what comes with the server, then what is for friends only.
pub(super) fn rows(choices: &Choices, sent: &Sent, place: Place) -> (Vec<Row>, Vec<Row>) {
    let own: Vec<&Added> = choices
        .own
        .iter()
        .filter(|one| one.place == place)
        .collect();
    let of_server =
        |file: &&File| file.place == place && !own.iter().any(|one| one.sha512.0 == file.sha512);
    let pack = &sent.pack;
    // The modpack comes first, which is where most of the mods are.
    let modpack = pack.modpack.iter().filter(|_| place == Place::Mod);
    let modpack = modpack.map(|pack| {
        let title = &pack.title;
        Row::server(title, title, &pack.number, &pack.from, false)
    });
    let files = pack.files.iter().filter(of_server).map(|file| {
        let next = place == Place::Mod && sent.next_start.contains(&file.name.to_lowercase());
        Row::server(&file.title, &file.name, &file.number, &file.from, next)
    });
    let server = modpack.chain(files).collect();
    (server, own.into_iter().map(Row::own).collect())
}

/// What the tab counts.
pub(super) fn count(choices: &Choices, sent: &Sent, place: Place) -> usize {
    let (server, own) = rows(choices, sent, place);
    server.len() + own.len()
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
    let mut now = format!("지금 보낼 파일 {sent}개 · {}", format_file_size(bytes));
    if by_themselves > 0 {
        now.push_str(&format!(", 직접 받는 파일 {by_themselves}개"));
    }
    (now, format!("{FROM_PC} {}", format_file_size(here)))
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
        };
        Sent {
            pack,
            next_start: HashSet::new(),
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
        assert_eq!(
            now,
            format!(
                "지금 보낼 파일 1개 · {}, 직접 받는 파일 1개",
                format_file_size(2 * 1024 * 1024)
            )
        );
        assert_eq!(
            here,
            format!("{FROM_PC} {}", format_file_size(2 * 1024 * 1024))
        );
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
}
