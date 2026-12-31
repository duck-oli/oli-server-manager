//! What the demo has to be found on Modrinth: the results of the mockup, what
//! putting one of them in takes, and the versions of what is there.

use std::{
    collections::{HashMap, HashSet},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use mcsm_core::{
    Error, Result,
    content::{
        From, Item, ItemId, Kind,
        choose::{Choice, Put},
        modrinth::{Channel, Found, Page, Query, Version, What},
    },
};
use mcsm_link::Place;
use tokio::sync::watch;

use super::{DemoBackend, later};
use crate::backend::Fut;

/// As many as one page of Modrinth's holds.
const PAGE: usize = 20;
/// When the versions of the mockup are of, the newest first: December 24 and 2,
/// November 11, October 20 and September 30 of 2025, at noon. That year is over, so the
/// page says it with them whenever this is run.
const DATES: [u64; 5] = [
    1_766_577_600,
    1_764_676_800,
    1_762_862_400,
    1_760_961_600,
    1_759_233_600,
];
const NEWEST: &str = "최신 버전";

#[derive(Default)]
pub(super) struct DemoFind {
    /// What a search of a kind finds, in place of the mockup's.
    results: HashMap<Kind, Vec<Found>>,
    searches: Vec<Query>,
    /// How many searches are told that they are too many.
    too_many: usize,
    /// What a project brings along, by its title and number.
    needs: HashMap<String, (String, String)>,
    /// The projects of which nothing fits.
    unfit: HashSet<String>,
    held_icons: Option<watch::Sender<bool>>,
    held_searches: Option<watch::Sender<bool>>,
    icons: Vec<String>,
    /// What every search says there is on all pages, in place of the count of
    /// what it has.
    total: Option<u32>,
    held_versions: Option<watch::Sender<bool>>,
    /// How many versions there are of each thing, beside those of the mockup.
    older: usize,
}

impl DemoBackend {
    /// What a search for content of `kind` goes through from now on.
    pub fn set_content_results(&self, kind: Kind, results: Vec<Found>) {
        self.lock().content.find.results.insert(kind, results);
    }

    /// Every search that was asked for, in that order.
    pub fn content_searches(&self) -> Vec<Query> {
        self.lock().content.find.searches.clone()
    }

    /// The next `times` searches are too many for Modrinth.
    pub fn set_content_too_many(&self, times: usize) {
        self.lock().content.find.too_many = times;
    }

    /// Whoever puts `project` in gets `title` with it.
    pub fn set_content_need(&self, project: &str, title: &str, number: &str) {
        let need = (title.to_string(), number.to_string());
        let needs = &mut self.lock().content.find.needs;
        needs.insert(project.to_string(), need);
    }

    /// Nothing of `project` fits any server from now on.
    pub fn set_content_unfit(&self, project: &str) {
        let unfit = &mut self.lock().content.find.unfit;
        unfit.insert(project.to_string());
    }

    /// Holds back the pictures from now on, until they are released.
    pub fn hold_content_icons(&self) {
        self.lock().content.find.held_icons = Some(watch::Sender::new(true));
    }

    pub fn release_content_icons(&self) {
        if let Some(held) = self.lock().content.find.held_icons.take() {
            held.send_replace(false);
        }
    }

    /// Holds back the answers of searches from now on, until they are released.
    pub fn hold_content_searches(&self) {
        self.lock().content.find.held_searches = Some(watch::Sender::new(true));
    }

    pub fn release_content_searches(&self) {
        if let Some(held) = self.lock().content.find.held_searches.take() {
            held.send_replace(false);
        }
    }

    /// Every search says from now on that there are `total` results, also
    /// where its pages end sooner.
    pub fn set_content_total(&self, total: u32) {
        self.lock().content.find.total = Some(total);
    }

    /// Holds back the lists of versions from now on, until they are released.
    pub fn hold_content_versions(&self) {
        self.lock().content.find.held_versions = Some(watch::Sender::new(true));
    }

    pub fn release_content_versions(&self) {
        if let Some(held) = self.lock().content.find.held_versions.take() {
            held.send_replace(false);
        }
    }

    /// Everything has `older` versions more from now on, older than the others.
    pub fn set_content_older_versions(&self, older: usize) {
        self.lock().content.find.older = older;
    }

    /// The addresses of the pictures that were asked for.
    pub fn content_icons(&self) -> Vec<String> {
        self.lock().content.find.icons.clone()
    }

    pub(in crate::demo) fn searched(&self, query: Query) -> Fut<Result<Page>> {
        let mut inner = self.lock();
        let offline = inner.content.offline;
        let find = &mut inner.content.find;
        find.searches.push(query.clone());
        let answer = if offline {
            Err(Error::Offline)
        } else if find.too_many > 0 {
            find.too_many -= 1;
            Err(Error::TooManyRequests)
        } else {
            Ok(page(find, &query))
        };
        let gate = find.held_searches.as_ref().map(watch::Sender::subscribe);
        later(gate, move || answer)
    }

    pub(in crate::demo) fn projects_in(&self, id: &str, kind: Kind) -> HashSet<String> {
        let inner = self.lock();
        let Some(folder) = inner.content.folders.get(id) else {
            return HashSet::new();
        };
        let wanted = folder.next.iter().flat_map(|next| &next.wanted);
        folder
            .items
            .iter()
            .chain(wanted)
            .filter(|(of, _)| *of == kind)
            .filter_map(|(_, item)| project_of(item))
            .collect()
    }

    pub(in crate::demo) fn versions_for(&self, id: &str, at: &ItemId) -> Fut<Result<Vec<Version>>> {
        let inner = self.lock();
        let folder = inner.content.folders.get(id);
        let found = folder.and_then(|folder| folder.items.iter().find(|(_, item)| item.at == *at));
        let mut versions = found.map_or_else(Vec::new, |(_, item)| versions_of(item));
        if let Some(last) = versions.last().cloned() {
            versions.extend((1..=inner.content.find.older).map(|n| {
                let number = format!("{}-{n}", last.number);
                Version {
                    id: format!("{}-{n}", last.id),
                    number,
                    published: last.published - Duration::from_secs(n as u64 * 86_400),
                    ..last.clone()
                }
            }));
        }
        let gate = inner.content.find.held_versions.as_ref();
        later(gate.map(watch::Sender::subscribe), move || Ok(versions))
    }

    pub(in crate::demo) fn icon_of(&self, url: String) -> Fut<Result<Vec<u8>>> {
        let find = &mut self.lock().content.find;
        find.icons.push(url);
        let gate = find.held_icons.as_ref().map(watch::Sender::subscribe);
        // The demo has no pictures: each gets its letter.
        later(gate, || Err(Error::Offline))
    }

    pub(in crate::demo) fn chosen_new(
        &self,
        id: &str,
        kind: Kind,
        project: String,
        version: Option<String>,
    ) -> Fut<Result<Choice>> {
        let inner = self.lock();
        let gate = inner.content.held_choices.as_ref();
        let gate = gate.map(watch::Sender::subscribe);
        let version = version.as_deref();
        let chosen = choice(&inner.content, id, kind, &project, version, None);
        later(gate, move || chosen)
    }

    /// As the core does: of the very file that is named, and of no other.
    pub(in crate::demo) fn chosen_over(
        &self,
        id: &str,
        kind: Kind,
        at: &ItemId,
        version: &str,
    ) -> Fut<Result<Choice>> {
        let inner = self.lock();
        let gate = inner.content.held_choices.as_ref();
        let gate = gate.map(watch::Sender::subscribe);
        let folder = inner.content.folders.get(id);
        let found = folder.and_then(|folder| {
            let mut of_kind = folder.items.iter().filter(|(of, _)| *of == kind);
            let (_, item) = of_kind.find(|(_, item)| item.at == *at)?;
            folder
                .waiting_for(item)
                .is_none()
                .then(|| project_of(item))?
        });
        let chosen = match found {
            Some(project) => choice(&inner.content, id, kind, &project, Some(version), Some(at)),
            None => {
                let path = at.as_str();
                let name = path.rsplit('/').next().unwrap_or(path).to_string();
                Err(Error::Changed { name })
            }
        };
        later(gate, move || chosen)
    }
}

fn project_of(item: &Item) -> Option<String> {
    match &item.from {
        From::Modrinth { project, .. } => Some(project.clone()),
        From::Own => None,
    }
}

fn page(find: &DemoFind, query: &Query) -> Page {
    let all = match &query.what {
        What::Content(kind) => {
            let set = find.results.get(kind).cloned();
            set.unwrap_or_else(|| mockup(*kind))
        }
        What::Friends { place, .. } => players_mockup(*place),
        What::Pack { .. } => Vec::new(),
    };
    let text = query.text.to_lowercase();
    let hits: Vec<Found> = all
        .into_iter()
        .filter(|hit| hit.title.to_lowercase().contains(&text))
        .filter(|hit| query.with.iter().all(|c| hit.categories.contains(c)))
        .filter(|hit| !query.without.iter().any(|c| hit.categories.contains(c)))
        .collect();
    let total = find.total.unwrap_or(hits.len() as u32);
    let hits = hits.into_iter().skip(query.offset as usize).take(PAGE);
    Page {
        hits: hits.collect(),
        total,
    }
}

fn choice(
    content: &super::DemoContent,
    id: &str,
    kind: Kind,
    project: &str,
    version: Option<&str>,
    over: Option<&ItemId>,
) -> Result<Choice> {
    if content.offline {
        return Err(Error::Offline);
    }
    let folder = content.folders.get(id);
    let there = folder.and_then(|folder| {
        let mut of_kind = folder.items.iter().filter(|(of, _)| *of == kind);
        of_kind.find(|(_, item)| match over {
            Some(at) => item.at == *at,
            None => project_of(item).as_deref() == Some(project),
        })
    });
    let mut chosen = Choice {
        puts: Vec::new(),
        on: Vec::new(),
        along: Vec::new(),
        clashes: Vec::new(),
        missing: Vec::new(),
    };
    let found = content.find.results.get(&kind).cloned();
    let found = found.unwrap_or_else(|| mockup(kind));
    let found = found.iter().find(|hit| hit.project == project);
    let title = match (found, there) {
        (Some(hit), _) => hit.title.clone(),
        (None, Some((_, item))) => item.name.clone(),
        (None, None) => project.to_string(),
    };
    if content.find.unfit.contains(project) {
        chosen.missing.push(title);
        return Ok(chosen);
    }
    let put = |project: &str, title: String, version: Version, over: Option<ItemId>| Put {
        kind,
        version,
        title,
        slug: project.to_string(),
        icon: None,
        terrain: None,
        over,
    };
    match (there, version) {
        (Some(_), None) => return Ok(chosen),
        (Some((_, item)), Some(version)) => {
            let listed = versions_of(item).into_iter().find(|of| of.id == version);
            let Some(listed) = listed else {
                return Ok(chosen);
            };
            let over = Some(item.at.clone());
            chosen.puts.push(put(project, title, listed, over));
        }
        (None, _) => {
            let new = self::version(project, &format!("{project}-new"), NEWEST, 0);
            chosen.puts.push(put(project, title, new, None));
        }
    }
    if let Some((title, number)) = content.find.needs.get(project) {
        let need = title.to_lowercase().replace(' ', "-");
        let new = self::version(&need, &format!("{need}-new"), number, 0);
        chosen.along.push(title.clone());
        chosen.puts.push(put(&need, title.clone(), new, None));
    }
    chosen.along.extend(content.along.clone());
    chosen.clashes = content.clashes.clone();
    chosen.missing = content.missing.clone();
    Ok(chosen)
}

fn version(project: &str, id: &str, number: &str, at: usize) -> Version {
    Version {
        id: id.to_string(),
        project: project.to_string(),
        number: number.to_string(),
        channel: Channel::Release,
        published: UNIX_EPOCH + Duration::from_secs(DATES[at]),
        games: Vec::new(),
        loaders: Vec::new(),
        environment: None,
        needs: Vec::new(),
        files: Vec::new(),
    }
}

/// As the mockup makes them up: the newest there is, and then the ones that
/// count down from the one that is there.
fn versions_of(item: &Item) -> Vec<Version> {
    let From::Modrinth {
        project,
        version: had,
        ..
    } = &item.from
    else {
        return Vec::new();
    };
    let now = item.version.clone().unwrap_or_default();
    let newest = item.newer.as_ref();
    let first = newest.map_or_else(|| now.clone(), |newer| newer.number.clone());
    let (before, last) = now.rsplit_once('.').unwrap_or(("", &now));
    let last: u32 = last.parse().unwrap_or(0);
    let mut numbers = vec![first];
    for down in 0..=last {
        if numbers.len() == DATES.len() {
            break;
        }
        let number = match before {
            "" => (last - down).to_string(),
            before => format!("{before}.{}", last - down),
        };
        if !numbers.contains(&number) {
            numbers.push(number);
        }
    }
    let id_of = |number: &str| match newest {
        _ if number == now => had.clone(),
        Some(newer) if number == newer.number => newer.version.clone(),
        _ => format!("{project}-{number}"),
    };
    numbers
        .iter()
        .enumerate()
        .map(|(at, number)| version(project, &id_of(number), number, at))
        .collect()
}

/// The results of `docs/design/content.html`.
/// What is found for friends to be given.
fn players_mockup(place: Place) -> Vec<Found> {
    let hit = |project: &str, title: &str, author: &str, description: &str, downloads| Found {
        project: project.to_string(),
        slug: project.to_string(),
        title: title.to_string(),
        author: author.to_string(),
        description: description.to_string(),
        categories: Vec::new(),
        loaders: Vec::new(),
        games: Vec::new(),
        downloads,
        modified: SystemTime::now() - Duration::from_secs(5 * 24 * 60 * 60),
        icon: None,
    };
    match place {
        Place::Mod => vec![
            hit(
                "sodium",
                "Sodium",
                "jellysquid3",
                "그리기를 빠르게 합니다",
                98_000_000,
            ),
            hit(
                "iris",
                "Iris Shaders",
                "coderbot",
                "셰이더를 켤 수 있게 합니다",
                71_000_000,
            ),
            hit(
                "modmenu",
                "Mod Menu",
                "Prospector",
                "모드 목록을 보여줍니다",
                63_000_000,
            ),
            hit(
                "zoomify",
                "Zoomify",
                "isXander",
                "화면을 당겨 봅니다",
                9_200_000,
            ),
        ],
        Place::ResourcePack => vec![
            hit(
                "fresh-animations",
                "Fresh Animations",
                "FreshLX",
                "몹의 움직임을 다듬습니다",
                24_000_000,
            ),
            hit(
                "faithful",
                "Faithful 32x",
                "Faithful",
                "원래 모습을 더 곱게 그립니다",
                8_600_000,
            ),
        ],
        Place::Shader => vec![
            hit(
                "complementary",
                "Complementary",
                "EminGT",
                "빛과 그림자를 더합니다",
                31_000_000,
            ),
            hit(
                "bsl",
                "BSL Shaders",
                "capttatsu",
                "부드러운 빛을 더합니다",
                19_000_000,
            ),
        ],
    }
}

fn mockup(kind: Kind) -> Vec<Found> {
    let hit = |project: &str,
               title: &str,
               author: &str,
               description: &str,
               categories: &[&str],
               downloads: u64,
               days: u64| Found {
        project: project.to_string(),
        slug: project.to_string(),
        title: title.to_string(),
        author: author.to_string(),
        description: description.to_string(),
        categories: categories.iter().map(|c| c.to_string()).collect(),
        loaders: Vec::new(),
        games: Vec::new(),
        downloads,
        modified: SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60),
        icon: None,
    };
    let terralith = hit(
        "terralith",
        "Terralith",
        "Starmute",
        "새로운 지형을 만듭니다",
        &["worldgen"],
        22_000_000,
        21,
    );
    match kind {
        Kind::Plugin => vec![
            hit(
                "chunky",
                "Chunky",
                "pop4959",
                "월드를 미리 만들어 둬서 돌아다닐 때 덜 끊깁니다",
                &["worldgen", "optimization"],
                12_400_000,
                3,
            ),
            hit(
                "bluemap",
                "BlueMap",
                "Blue",
                "웹 브라우저로 보는 3D 지도",
                &["management", "utility"],
                4_100_000,
                7,
            ),
            hit(
                "viaversion",
                "ViaVersion",
                "ViaVersion",
                "새 버전의 게임으로도 접속할 수 있게 합니다",
                &["utility"],
                29_000_000,
                1,
            ),
            hit(
                "simple-voice-chat",
                "Simple Voice Chat",
                "henkelmax",
                "가까이 있는 사람과 음성으로 이야기합니다",
                &["social"],
                51_000_000,
                14,
            ),
        ],
        Kind::Mod => vec![
            hit(
                "ferrite-core",
                "Ferrite Core",
                "malte0811",
                "메모리를 덜 씁니다",
                &["optimization"],
                83_000_000,
                30,
            ),
            hit(
                "farmers-delight",
                "Farmer’s Delight",
                "vectorwing",
                "요리와 농사를 늘립니다",
                &["food"],
                37_000_000,
                14,
            ),
            terralith,
        ],
        Kind::DataPack => vec![
            terralith,
            hit(
                "incendium",
                "Incendium",
                "Starmute",
                "네더를 새로 꾸밉니다",
                &["worldgen", "adventure"],
                9_400_000,
                30,
            ),
        ],
    }
}
