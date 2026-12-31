//! Measures local and loopback-remote speed: `cargo run --release --example bench -- <empty dir>`
use janus_core::{compare, execute, model::*, progress::*, scan::*};
use janus_remote::{identity::Identity, permissions::Access, session::HostContext, sync::*, transport::quic};
use std::{fs, path::Path, sync::Arc, time::Instant};
fn plan(l: &Path, r: &Path) -> (SyncPlan, TreeSnapshot, f64) {
    let t = Instant::now();
    let (a, b) = (scan(l, Default::default(), Default::default()), scan(r, Default::default(), Default::default()));
    let p = compare::plan((&a.snapshot, true), (&b.snapshot, true), SyncMode::OneWayUpdate, Direction::LeftToRight, None, &Default::default()).unwrap();
    (p, b.snapshot, t.elapsed().as_secs_f64())
}
#[tokio::main]
async fn main() {
    let d = std::path::PathBuf::from(std::env::args().nth(1).expect("directory"));
    for (name, n, size) in [("small", 20_000usize, 4096usize), ("large", 2, 1 << 30)] {
        let (src, loc, rem) = (d.join(name), d.join("local"), d.join("remote"));
        for p in [&src, &loc, &rem] { fs::create_dir_all(p).unwrap(); }
        let buf: Vec<u8> = (0..size).map(|i| (i * 31 % 251) as u8).collect();
        for i in 0..n { let s = src.join(format!("{}", i / 500)); fs::create_dir_all(&s).unwrap(); fs::write(s.join(format!("{i}")), &buf).unwrap(); }
        drop(buf);
        let mb = (n * size) as f64 / 1e6;
        let (p, _, _) = plan(&src, &loc);
        let t = Instant::now();
        let r = execute::execute(&p, &src, &loc, RunControl::new(), Progress::new(1, 1));
        let s = t.elapsed().as_secs_f64();
        println!("{name} local: {} files, {mb:.0} MB in {s:.2}s = {:.0} files/s, {:.0} MB/s, errors {}", r.copied, n as f64 / s, mb / s, r.errors.len());
        println!("{name} rescan+compare both sides: {:.3}s", plan(&src, &loc).2);
        let ctx = Arc::new(HostContext::new(Identity::generate(), "h".into()));
        ctx.shares.lock().add("s", rem.clone(), Access::ReadWrite);
        let code = ctx.pairing.start();
        let ep = quic::server_endpoint("127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = ep.local_addr().unwrap().to_string();
        tokio::spawn(quic::serve(ep, ctx));
        let ses = Arc::new(RemoteSession::connect(&addr, Identity::generate(), "c", Some(&code), Default::default(), |_| false).await.unwrap());
        let (p, snap, _) = plan(&src, &rem);
        let t = Instant::now();
        let r = execute_remote(ses, "s".into(), Arc::new(p), &src, Arc::new(snap), RunControl::new(), Progress::new(1, 1)).await;
        let s = t.elapsed().as_secs_f64();
        println!("{name} remote (loopback, encrypted): {} files in {s:.2}s = {:.0} files/s, {:.0} MB/s, errors {}", r.copied, n as f64 / s, mb / s, r.errors.len());
        for p in [&src, &loc, &rem] { fs::remove_dir_all(p).unwrap(); }
    }
}
