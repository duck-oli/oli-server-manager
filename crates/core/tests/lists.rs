//! What reading a long list from outside takes of memory.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use async_trait::async_trait;
use mcsm_core::Result;
use mcsm_core::http::Fetch;
use mcsm_core::model::{ArclightLoader, ServerKind};
use mcsm_core::provider::provider;
use serde_json::{Value, json};

/// What is taken now, and the most that was, in bytes.
static TAKEN: AtomicUsize = AtomicUsize::new(0);
static MOST: AtomicUsize = AtomicUsize::new(0);

struct Counted;

unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let now = TAKEN.fetch_add(layout.size(), Relaxed) + layout.size();
        MOST.fetch_max(now, Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        TAKEN.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static COUNTED: Counted = Counted;

/// Pages of a hundred releases with long notes, the last one with a single one.
struct Pages(Vec<Vec<u8>>);

#[async_trait]
impl Fetch for Pages {
    async fn get(&self, url: &str) -> Result<Vec<u8>> {
        let page = url.split("&page=").nth(1).unwrap_or("1");
        Ok(self.0[page.parse::<usize>().unwrap() - 1].clone())
    }

    async fn post_json(&self, _: &str, _: &Value) -> Result<Vec<u8>> {
        unreachable!()
    }
}

fn release(number: usize) -> Value {
    let name = format!("arclight-forge-1.20.1-1.0.{number}.jar");
    json!({
        "draft": false,
        "prerelease": false,
        "body": "What is new. ".repeat(2000),
        "assets": [{
            "browser_download_url": format!("https://github.com/a/{name}"),
            "name": name,
            "size": 1,
            "digest": null,
        }],
    })
}

/// Nothing of an entry stays but what is asked for: neither the notes nor the
/// pages before are held while the next one is read.
#[tokio::test]
async fn a_long_list_takes_little_more_than_one_page_of_it() {
    let page = |count| serde_json::to_vec(&vec![release(count); count]).unwrap();
    let pages = Pages(vec![page(100), page(100), page(100), page(1)]);
    let one = pages.0[0].len();
    let forge = provider(ServerKind::Arclight, Some(ArclightLoader::Forge));

    let before = TAKEN.load(Relaxed);
    MOST.store(before, Relaxed);
    let versions = forge.versions(&pages).await.unwrap();
    let most = MOST.load(Relaxed) - before;

    assert_eq!(versions.len(), 1);
    assert!(most < one * 3 / 2, "{most} for pages of {one}");
}
