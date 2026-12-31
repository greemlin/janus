//! Two real engine instances talking over QUIC on the loopback network.

use janus_core::compare;
use janus_core::model::*;
use janus_core::progress::{Progress, RunControl};
use janus_core::scan::{scan, ScanOptions};
use janus_remote::identity::Identity;
use janus_remote::permissions::Access;
use janus_remote::session::HostContext;
use janus_remote::sync::{execute_remote, RemoteSession};
use janus_remote::transport::quic;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use tempfile::tempdir;

fn host(root: &Path, access: Access) -> (Arc<HostContext>, String, String) {
    let ctx = Arc::new(HostContext::new(Identity::generate(), "Host".into()));
    ctx.shares.lock().add("s", root.into(), access);
    let code = ctx.pairing.start();
    let ep = quic::server_endpoint("127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = ep.local_addr().unwrap().to_string();
    tokio::spawn(quic::serve(ep, ctx.clone()));
    (ctx, code, addr)
}

async fn join(addr: &str, code: &str) -> Arc<RemoteSession> {
    Arc::new(RemoteSession::connect(addr, Identity::generate(), "Client", Some(code), Default::default(), |_| false).await.unwrap())
}

async fn run(s: &Arc<RemoteSession>, local: &Path, mode: SyncMode, dir: Direction, prev: Option<&TreeSnapshot>) -> (janus_core::execute::ExecReport, TreeSnapshot) {
    let o = CompareOptions::default();
    let l = scan(local, ScanOptions::default(), Default::default());
    let (r, ok, _) = s.client().await.unwrap().scan("s", false).await.unwrap();
    let plan = compare::plan((&l.snapshot, l.complete), (&r, ok), mode, dir, prev, &o).unwrap();
    let p = Progress::new(plan.executable().count() as u64, plan.bytes_to_copy());
    let rep = execute_remote(s.clone(), "s".into(), Arc::new(plan), local, Arc::new(r), RunControl::new(), p).await;
    let l = scan(local, ScanOptions::default(), Default::default()).snapshot;
    let (r, _, _) = s.client().await.unwrap().scan("s", false).await.unwrap();
    (rep, compare::synced_base(&l, &r, &o))
}

fn files(p: &Path) -> Vec<(String, Vec<u8>)> {
    scan(p, ScanOptions::default(), Default::default()).snapshot.entries.values()
        .filter(|e| !e.is_dir).map(|e| (e.rel.clone(), fs::read(p.join(&e.rel)).unwrap())).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn update_and_mirror_in_both_directions() {
    let (h, l) = (tempdir().unwrap(), tempdir().unwrap());
    fs::create_dir(l.path().join("sub")).unwrap();
    for i in 0..200 { fs::write(l.path().join(format!("sub/{i}.txt")), format!("file {i}")).unwrap(); }
    fs::write(l.path().join("big.bin"), vec![7u8; 3_000_000]).unwrap();
    fs::write(h.path().join("extra.txt"), "x").unwrap();
    let (_c, code, addr) = host(h.path(), Access::ReadWrite);
    let s = join(&addr, &code).await;
    let (r, _) = run(&s, l.path(), SyncMode::OneWayUpdate, Direction::LeftToRight, None).await;
    assert_eq!((r.copied, r.errors.len()), (201, 0));
    assert!(h.path().join("extra.txt").exists(), "Update never deletes");
    let (r, _) = run(&s, l.path(), SyncMode::OneWayUpdate, Direction::LeftToRight, None).await;
    assert_eq!(r.copied, 0, "only differences are sent");
    let (r, _) = run(&s, l.path(), SyncMode::Mirror, Direction::LeftToRight, None).await;
    assert_eq!((r.deleted, r.errors.len()), (1, 0));
    assert_eq!(files(l.path()), files(h.path()));
    fs::remove_file(h.path().join("sub/0.txt")).unwrap();
    fs::write(h.path().join("new.txt"), "from host").unwrap();
    let (r, _) = run(&s, l.path(), SyncMode::Mirror, Direction::RightToLeft, None).await;
    assert_eq!((r.copied, r.deleted, r.errors.len()), (1, 1, 0));
    assert_eq!(files(l.path()), files(h.path()));
}

#[tokio::test(flavor = "multi_thread")]
async fn two_way_moves_changes_and_deletions() {
    let (h, l) = (tempdir().unwrap(), tempdir().unwrap());
    fs::write(l.path().join("a"), "a").unwrap();
    fs::write(h.path().join("b"), "b").unwrap();
    let (_c, code, addr) = host(h.path(), Access::ReadWrite);
    let s = join(&addr, &code).await;
    let (r, base) = run(&s, l.path(), SyncMode::TwoWay, Direction::LeftToRight, None).await;
    assert_eq!((r.copied, r.deleted), (2, 0));
    fs::remove_file(h.path().join("a")).unwrap();
    let (r, _) = run(&s, l.path(), SyncMode::TwoWay, Direction::LeftToRight, Some(&base)).await;
    assert_eq!((r.copied, r.deleted), (0, 1));
    assert!(!l.path().join("a").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn permissions_and_escapes_are_enforced() {
    let (h, l) = (tempdir().unwrap(), tempdir().unwrap());
    fs::write(h.path().join("ok"), "ok").unwrap();
    fs::write(l.path().join("up"), "up").unwrap();
    let (ctx, code, addr) = host(h.path(), Access::ReadOnly);
    let s = join(&addr, &code).await;
    let mut c = s.client().await.unwrap();
    assert!(c.put_file("s", "up", &l.path().join("up"), &mut |_| true).await.is_err());
    assert!(c.delete("s", "ok").await.is_err());
    assert!(c.list_shares().await.is_ok(), "stream stays usable after a refusal");
    let evil = FileEntry { rel: "../../etc/passwd".into(), size: 1, mtime: 0, mtime_nanos: 0, is_dir: false, is_symlink: false, hash: None };
    assert!(c.get_file("s", &evil, &l.path().join("stolen"), &mut |_| true).await.is_err());
    assert!(!l.path().join("stolen").exists());
    // Revoking works on a connection that is already open.
    let id = ctx.trust.lock().list()[0].id;
    ctx.trust.lock().revoke(&id);
    assert!(c.list_shares().await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_rules() {
    let h = tempdir().unwrap();
    let (ctx, code, addr) = host(h.path(), Access::ReadWrite);
    let wrong = if code == "00000000" { "11111111" } else { "00000000" };
    let go = |c: Option<String>| { let a = addr.clone(); async move { RemoteSession::connect(&a, Identity::generate(), "X", c.as_deref(), Default::default(), |_| false).await } };
    assert!(go(None).await.is_err());
    assert!(go(Some(wrong.into())).await.is_err());
    assert!(ctx.trust.lock().list().is_empty());
    assert!(go(Some(code.clone())).await.is_ok());
    assert!(go(Some(code)).await.is_err(), "codes are single use");
}

#[tokio::test(flavor = "multi_thread")]
async fn interrupted_transfers_resume_both_ways() {
    let (h, l) = (tempdir().unwrap(), tempdir().unwrap());
    let data: Vec<u8> = (0..4_000_000u32).map(|i| (i % 251) as u8).collect();
    fs::write(h.path().join("down"), &data).unwrap();
    fs::write(l.path().join("up"), &data).unwrap();
    let (_c, code, addr) = host(h.path(), Access::ReadWrite);
    let s = join(&addr, &code).await;
    let (snap, _, _) = s.client().await.unwrap().scan("s", false).await.unwrap();
    let e = &snap.entries["down"];
    let mut n = 0;
    assert!(s.client().await.unwrap().get_file("s", e, &l.path().join("down"), &mut |b| { n += b; n < 1_000_000 }).await.is_err());
    assert!(!l.path().join("down").exists(), "no half-written file");
    let mut first = None;
    s.client().await.unwrap().get_file("s", e, &l.path().join("down"), &mut |b| { first.get_or_insert(b); true }).await.unwrap();
    assert!(first.unwrap() >= 1_000_000, "resumed instead of restarting");
    assert_eq!(fs::read(l.path().join("down")).unwrap(), data);
    let mut n = 0;
    assert!(s.client().await.unwrap().put_file("s", "up", &l.path().join("up"), &mut |b| { n += b; n < 1_000_000 }).await.is_err());
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    s.client().await.unwrap().put_file("s", "up", &l.path().join("up"), &mut |_| true).await.unwrap();
    assert_eq!(fs::read(h.path().join("up")).unwrap(), data);
}

#[tokio::test(flavor = "multi_thread")]
async fn bandwidth_limits_hold_on_both_computers() {
    const MB: u64 = 1 << 20;
    let (h, l) = (tempdir().unwrap(), tempdir().unwrap());
    let (ctx, code, addr) = host(h.path(), Access::ReadWrite);
    let s = join(&addr, &code).await;
    // (who limits, direction of the copy)
    for (i, dir) in [Direction::LeftToRight, Direction::LeftToRight, Direction::RightToLeft, Direction::RightToLeft].into_iter().enumerate() {
        let b = [&s.limits.up, &ctx.limits.down, &s.limits.down, &ctx.limits.up][i];
        let src = if dir == Direction::LeftToRight { l.path() } else { h.path() };
        for n in 0..3 { fs::write(src.join(format!("{i}-{n}")), vec![i as u8; 2 * MB as usize]).unwrap(); }
        b.set(4 * MB);
        let t = std::time::Instant::now();
        let (r, _) = run(&s, l.path(), SyncMode::OneWayUpdate, dir, None).await;
        let secs = t.elapsed().as_secs_f64();
        b.set(0);
        assert_eq!((r.copied, r.errors.len()), (3, 0));
        assert!((1.3..3.0).contains(&secs), "case {i}: 6 MB at 4 MB/s took {secs:.2}s");
    }
    assert_eq!(files(l.path()), files(h.path()));
}
