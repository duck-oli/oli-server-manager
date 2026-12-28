//! What the connection writes to the log. Alone in its process, as there is one log
//! for all threads.

mod common;

use std::{
    collections::BTreeSet,
    io::{self, Write},
    sync::{Arc, Mutex},
};

use common::*;
use mcsm_link::{Invite, Linked, Secret, may_log};
use tokio::net::TcpListener;
use tracing_subscriber::{filter::filter_fn, fmt::MakeWriter, layer::SubscriberExt};

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Log {
    type Writer = Log;

    fn make_writer(&'a self) -> Log {
        self.clone()
    }
}

#[tokio::test]
async fn the_log_tells_nothing_of_who_and_where() {
    let log = Log::default();
    let targets: Arc<Mutex<BTreeSet<String>>> = Arc::default();
    let seen = targets.clone();
    // Every level there is, more than an app writes.
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .with_writer(log.clone())
        .finish()
        .with(filter_fn(move |line| {
            let target = line.target();
            seen.lock().unwrap().insert(target.to_string());
            may_log(target)
        }));
    tracing::subscriber::set_global_default(subscriber).unwrap();

    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = server.local_addr().unwrap().port();
    let door = TestDoor::with(vec![tcp(port)]);
    let host = open(&door).await;
    let wrong = Invite {
        secret: Secret::new([8; 32]),
        ..invite(&door)
    };
    let refused = dial(3, wrong, &host);
    until(&refused, Linked::Refused).await;
    let friend = join(2, &door, &host).await;
    let carried = friend.carry("one").await.unwrap();
    let _game = tokio::net::TcpStream::connect(("127.0.0.1", carried.port())).await;
    server.accept().await.unwrap();
    // A name that cannot be sent.
    door.told
        .send_modify(|told| told.servers[0].name = "Alice\n".into());
    wait("the list was sent", || {
        String::from_utf8_lossy(&log.0.lock().unwrap()).contains("cannot be sent")
    })
    .await;
    host.cut_all();
    drop(carried);
    friend.close().await;
    host.close().await;

    let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    for said in [
        "a friend is connected",
        "a friend is gone",
        "Refused",
        "Direct",
    ] {
        assert!(log.contains(said), "{said}: {log}");
    }
    let hex = |id: [u8; 32]| {
        id[..4]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    let ids = [1, 2, 3].map(|seed| hex(mcsm_link::Key::new([seed; 32]).id()));
    let port = format!(":{port}");
    let others = ["127.", "Alice", "0707", "7, 7", &port];
    for secret in ids.iter().map(String::as_str).chain(others) {
        assert!(!log.contains(secret), "{secret}: {log}");
    }
    // Nobody else writes whom `may_log` does not know.
    let targets = targets.lock().unwrap();
    let others: Vec<_> = targets
        .iter()
        .filter(|target| may_log(target) && !target.starts_with("mcsm_link"))
        .collect();
    assert!(targets.iter().any(|target| target.starts_with("iroh")));
    assert_eq!(others, Vec::<&String>::new());
}
