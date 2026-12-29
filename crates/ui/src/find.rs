//! Finding on Modrinth: the box a name is typed into, the categories that narrow the
//! search, and what was found. None of the three knows of a server or of an app: whoever
//! shows them says by [`Finds`] whom they ask.

mod filters;
mod results;
mod search_box;

use std::{pin::Pin, rc::Rc, sync::Arc};

use mcsm_core::{
    Result,
    content::modrinth::{Page, Query},
};

pub use filters::{Filters, Narrowed};
pub use results::{Lead, Marks, Pressed, Results, Words, modrinth_page};
pub use search_box::{SearchBox, Searched, Typed};

/// Modrinth's categories of mods, plugins and data packs, as they are called.
/// Those it has beside these are not shown.
pub const CONTENT_CATEGORIES: [(&str, &str); 18] = [
    ("adventure", "모험"),
    ("decoration", "장식"),
    ("economy", "경제"),
    ("equipment", "장비"),
    ("food", "음식"),
    ("game-mechanics", "게임 규칙"),
    ("library", "라이브러리"),
    ("magic", "마법"),
    ("management", "관리"),
    ("minigame", "미니게임"),
    ("mobs", "몹"),
    ("optimization", "최적화"),
    ("social", "소통"),
    ("storage", "저장"),
    ("technology", "기술"),
    ("transportation", "이동"),
    ("utility", "편의"),
    ("worldgen", "월드 생성"),
];

/// The same of resource packs and of shaders.
pub const PACK_CATEGORIES: [(&str, &str); 10] = [
    ("vanilla-like", "바닐라풍"),
    ("realistic", "사실적"),
    ("simplistic", "단순"),
    ("themed", "테마"),
    ("utility", "편의"),
    ("decoration", "장식"),
    ("16x", "16x"),
    ("32x", "32x"),
    ("64x", "64x"),
    ("128x", "128x"),
];
pub const SHADER_CATEGORIES: [(&str, &str); 7] = [
    ("vanilla-like", "바닐라풍"),
    ("realistic", "사실적"),
    ("fantasy", "판타지"),
    ("cartoon", "만화풍"),
    ("low", "저사양"),
    ("medium", "중간"),
    ("high", "고사양"),
];

/// An answer that is waited for on the thread of the window.
pub type Fut<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// Where what is found comes from.
pub trait Finds {
    /// One page of what Modrinth finds.
    fn search(&self, query: Query) -> Fut<Result<Page>>;
    /// The picture at this address of Modrinth's, to be drawn. Fetching it is given up
    /// once the answer is dropped.
    fn picture(&self, url: String) -> Fut<Result<Vec<u8>>>;
}

impl<T: Finds + ?Sized> Finds for Arc<T> {
    fn search(&self, query: Query) -> Fut<Result<Page>> {
        (**self).search(query)
    }

    fn picture(&self, url: String) -> Fut<Result<Vec<u8>>> {
        (**self).picture(url)
    }
}

impl<T: Finds + ?Sized> Finds for Rc<T> {
    fn search(&self, query: Query) -> Fut<Result<Page>> {
        (**self).search(query)
    }

    fn picture(&self, url: String) -> Fut<Result<Vec<u8>>> {
        (**self).picture(url)
    }
}
