//! How much goes through on this PC, to be compared before and after a change. It
//! proves nothing, so it is run by hand:
//! `cargo test -p mcsm-link --release --test measure -- --ignored --nocapture --test-threads 1`

mod common;

use std::{
    net::UdpSocket as StdSocket,
    time::{Duration, Instant},
};

use common::*;
use mcsm_link::Reachable;
use tokio::{io::AsyncReadExt, net::UdpSocket};

/// As long as a voice's.
const PACKET: usize = 160;
const SECONDS: u64 = 5;
const ROUNDS: usize = 3;

/// Sends so many a second to `to` and tells how many came back, and after how long
/// each: the middle one and the one that 99 of 100 are faster than, in microseconds.
fn voice(to: u16, rate: u64) -> (u64, usize, u128, u128) {
    let program = StdSocket::bind("127.0.0.1:0").unwrap();
    program.connect(("127.0.0.1", to)).unwrap();
    let hears = program.try_clone().unwrap();
    hears
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let began = Instant::now();
    let heard = std::thread::spawn(move || {
        let mut delays = Vec::new();
        let mut packet = [0; PACKET];
        while let Ok(read) = hears.recv(&mut packet) {
            if read == PACKET {
                let sent = u128::from_be_bytes(packet[..16].try_into().unwrap());
                delays.push(began.elapsed().as_micros().saturating_sub(sent));
            }
        }
        delays
    });
    let sent = rate * SECONDS;
    for number in 0..sent {
        let due = began + Duration::from_micros(number * 1_000_000 / rate);
        if let Some(wait) = due.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
        let mut packet = [0; PACKET];
        packet[..16].copy_from_slice(&began.elapsed().as_micros().to_be_bytes());
        program.send(&packet).ok();
    }
    let mut delays = heard.join().unwrap();
    delays.sort_unstable();
    let at = |part: usize| delays.get(delays.len() * part / 100).copied().unwrap_or(0);
    (sent, delays.len(), at(50), at(99))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "measures, and takes a minute"]
async fn how_much_voice_goes_through() {
    let server = UdpSocket::bind("127.0.0.2:0").await.unwrap();
    let port = server.local_addr().unwrap().port();
    let ports = vec![tcp(1), udp(port)];
    let door = TestDoor::with(ports.clone());
    let at = Reachable::new(1, Some("127.0.0.2".parse().unwrap()), ports);
    door.reach.lock().unwrap().insert("one".into(), at);
    let host = open(&door).await;
    let friend = join(2, &door, &host).await;
    let _carried = friend.carry("one").await.unwrap();
    tokio::spawn(async move {
        let mut buffer = vec![0; 65536];
        loop {
            if let Ok((length, from)) = server.recv_from(&mut buffer).await {
                server.send_to(&buffer[..length], from).await.ok();
            }
        }
    });
    for rate in [50, 1000] {
        for round in 0..ROUNDS {
            let run = tokio::task::spawn_blocking(move || voice(port, rate));
            let (sent, came, middle, slow) = run.await.unwrap();
            let each_second = came as u64 / SECONDS;
            println!(
                "voice {rate}/s round {round}: sent {sent}, back {came} ({each_second}/s), \
                 delay {middle} us in the middle, {slow} us for 99 of 100"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "measures, and takes a minute"]
async fn how_fast_a_file_comes() {
    const FILE: usize = 128 << 20;
    let door = TestDoor::new();
    let folder = tempfile::tempdir().unwrap();
    let bytes: Vec<u8> = (0..FILE).map(|at| (at / 3) as u8).collect();
    std::fs::write(folder.path().join("mod"), bytes).unwrap();
    door.list([5; 64], folder.path().join("mod"));
    let host = open(&door).await;
    let friend = join(2, &door, &host).await;
    for round in 0..ROUNDS + 1 {
        let began = Instant::now();
        let mut coming = friend.bytes([5; 64], 0).await.unwrap();
        let mut piece = vec![0; 64 << 10];
        let mut read = 0;
        loop {
            match coming.read(&mut piece).await.unwrap() {
                0 => break,
                more => read += more,
            }
        }
        assert_eq!(read, FILE);
        let rate = FILE as f64 / (1 << 20) as f64 / began.elapsed().as_secs_f64();
        // The first reads the file from the disk.
        println!("file round {round}: {rate:.1} MB/s");
    }
}
