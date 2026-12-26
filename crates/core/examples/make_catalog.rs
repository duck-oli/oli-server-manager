//! Makes `assets/catalog.json`, the lists that come with the app, from the real
//! sources. Run it before a release: `cargo run -p mcsm-core --example make_catalog`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

use async_trait::async_trait;
use mcsm_core::Result;
use mcsm_core::catalog::bundle;
use mcsm_core::http::{Fetch, Http};
use mcsm_core::paths::Paths;
use mcsm_core::store::write_atomic;
use serde_json::Value;

/// `Http`, counting the requests to each host.
struct Counted {
    http: Http,
    requests: Mutex<BTreeMap<String, u32>>,
}

impl Counted {
    fn count(&self, url: &str) {
        let host = url.split('/').nth(2).unwrap_or(url);
        let mut requests = self.requests.lock().expect("counter");
        *requests.entry(host.to_string()).or_default() += 1;
    }
}

#[async_trait]
impl Fetch for Counted {
    async fn get(&self, url: &str) -> Result<Vec<u8>> {
        self.count(url);
        self.http.get(url).await
    }

    async fn post_json(&self, url: &str, body: &Value) -> Result<Vec<u8>> {
        self.count(url);
        self.http.post_json(url, body).await
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    // `Http` keeps nothing under these folders.
    let paths = Paths::with_roots(&assets, &assets);
    let fetch = Counted {
        http: Http::new(&paths)?,
        requests: Mutex::default(),
    };
    // An error here, naming the kind and version at fault, writes nothing.
    let made = bundle(&fetch).await?;
    write_atomic(&assets.join("catalog.json"), &made.bytes)?;

    println!("catalog.json: {} bytes", made.bytes.len());
    for (kind, version) in &made.left_out {
        println!("left out {kind} {version}: it has no build yet");
    }
    for (host, count) in fetch.requests.lock().expect("counter").iter() {
        println!("{count:4} requests to {host}");
    }
    Ok(())
}
