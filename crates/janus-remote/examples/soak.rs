//! Long-run check: keeps changing files and syncing them over an encrypted
//! connection, printing memory use. `cargo run --release --example soak -- <empty dir> <seconds>`
use janus_core::{compare, model::*, progress::*, scan::*};
use janus_remote::{identity::Identity, permissions::Access, session::HostContext, sync::*, transport::quic};
use std::{fs, sync::Arc, time::Instant};

fn status(key: &str) -> u64 {
    fs::read_to_string("/proc/self/status").unwrap_or_default().lines()
        .find_map(|l| l.strip_prefix(key)?.split_whitespace().next()?.parse().ok()).unwrap_or(0)
}

#[tokio::main]
async fn main() {
    let d = std::path::PathBuf::from(std::env::args().nth(1).expect("directory"));
    let secs: u64 = std::env::args().nth(2).and_then(|s| s.parse().ok()).unwrap_or(600);
    let (a, b) = (d.join("a"), d.join("b"));
    for p in [&a, &b] { fs::create_dir_all(p).unwrap(); }
    let ctx = Arc::new(HostContext::new(Identity::generate(), "host".into()));
    ctx.shares.lock().add("s", b.clone(), Access::ReadWrite);
    let code = ctx.pairing.start();
    let ep = quic::server_endpoint("127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = ep.local_addr().unwrap().to_string();
    tokio::spawn(quic::serve(ep, ctx));
    let ses = Arc::new(RemoteSession::connect(&addr, Identity::generate(), "client", Some(&code), Default::default(), |_| false).await.unwrap());
    let (start, mut shown, mut files, mut errors) = (Instant::now(), 0, 0u64, 0usize);
    let mut round = 0u64;
    while start.elapsed().as_secs() < secs {
        // Files of changing size, sent in alternating directions.
        let (from, dir) = if round % 2 == 0 { (&a, Direction::LeftToRight) } else { (&b, Direction::RightToLeft) };
        for i in 0..200u64 { fs::write(from.join(i.to_string()), vec![round as u8; ((round * 37 + i * 911) % 60_000) as usize + 1]).unwrap(); }
        let (l, r) = (scan(&a, Default::default(), Default::default()), scan(&b, Default::default(), Default::default()));
        let p = compare::plan((&l.snapshot, true), (&r.snapshot, true), SyncMode::OneWayUpdate, dir, None, &Default::default()).unwrap();
        let rep = execute_remote(ses.clone(), "s".into(), Arc::new(p), &a, Arc::new(r.snapshot), RunControl::new(), Progress::new(1, 1)).await;
        files += rep.copied;
        errors += rep.errors.len();
        for i in 0..200 { if fs::read(a.join(i.to_string())).unwrap() != fs::read(b.join(i.to_string())).unwrap() { errors += 1; } }
        round += 1;
        if start.elapsed().as_secs() / 60 >= shown {
            shown += 1;
            println!("{:>5}s  syncs {round}  files {files}  problems {errors}  memory {} MB  open files {}  threads {}", start.elapsed().as_secs(),
                status("VmRSS:") / 1024, fs::read_dir("/proc/self/fd").map(|d| d.count()).unwrap_or(0), status("Threads:"));
        }
    }
    println!("finished: syncs {round}  files {files}  problems {errors}  memory {} MB", status("VmRSS:") / 1024);
}
