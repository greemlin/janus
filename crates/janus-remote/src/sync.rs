//! Runs a whole [`SyncPlan`] between a local folder (left) and a remote share
//! (right): several files in flight, pause/cancel, reconnect and resume.

use crate::identity::{DeviceId, Identity};
use crate::limit::{Bucket, Limits};
use crate::session::Client;
use crate::transport::quic::{self, BiStream};
use janus_core::execute::{ExecError, ExecReport};
use janus_core::model::*;
use janus_core::pathsafe::safe_join;
use janus_core::progress::{Progress, RunControl};
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Files in flight. Small files wait for the disk together, so more of them
/// at once is much faster; large ones already fill the connection.
const STREAMS: usize = 128;
const LARGE_AT_ONCE: usize = 4;
const LARGE_FILE: u64 = 16 << 20;
const RETRIES: u32 = 5;

/// A connection to one paired computer. Reopens itself when the network drops
/// and refuses to continue if a different computer answers.
pub struct RemoteSession {
    addr: String,
    endpoint: quinn::Endpoint,
    identity: Identity,
    name: String,
    conn: tokio::sync::Mutex<quinn::Connection>,
    pub server_id: DeviceId,
    pub server_name: String,
    /// This computer's bandwidth limits; may be changed during a sync.
    pub limits: Arc<Limits>,
    peer_down: Arc<Bucket>,
}

async fn dial(ep: &quinn::Endpoint, addr: &str) -> anyhow::Result<quinn::Connection> {
    let mut last = anyhow::anyhow!("address not found: {addr}");
    for a in tokio::net::lookup_host(addr).await?.filter(|a| a.is_ipv4()) {
        match tokio::time::timeout(Duration::from_secs(8), quic::connect(ep, a)).await {
            Ok(Ok(c)) => return Ok(c),
            Ok(Err(e)) => last = e,
            Err(_) => last = anyhow::anyhow!("no answer from {a}"),
        }
    }
    Err(last)
}

async fn login(conn: &quinn::Connection, id: &Identity, name: &str) -> anyhow::Result<Client<BiStream>> {
    let s = quic::open(conn).await?;
    let binding = s.binding()?;
    Client::connect(s, binding, id, name).await
}

impl RemoteSession {
    /// Connect. `known` says whether we already paired with that host; otherwise
    /// (or if the host forgot us) a pairing code is required.
    pub async fn connect(addr: &str, identity: Identity, name: &str, code: Option<&str>, limits: Arc<Limits>, known: impl Fn(&DeviceId) -> bool) -> anyhow::Result<Self> {
        let endpoint = quic::client_endpoint()?;
        let conn = dial(&endpoint, addr).await?;
        let mut c = login(&conn, &identity, name).await?;
        if !(c.trusted && known(&c.server_id)) {
            let code = code.ok_or_else(|| anyhow::anyhow!("not paired yet: enter the pairing code shown on the other computer"))?;
            c.pair(code).await?;
        }
        Ok(Self { limits, peer_down: Default::default(), addr: addr.into(), endpoint, identity, name: name.into(), server_id: c.server_id, server_name: c.server_name.clone(), conn: tokio::sync::Mutex::new(conn) })
    }

    /// Open a fresh authenticated stream, reconnecting if necessary.
    pub async fn client(&self) -> anyhow::Result<Client<BiStream>> {
        let conn = {
            let mut g = self.conn.lock().await;
            if g.close_reason().is_some() {
                *g = dial(&self.endpoint, &self.addr).await?;
            }
            g.clone()
        };
        let mut c = login(&conn, &self.identity, &self.name).await?;
        (c.limits, c.peer_down) = (self.limits.clone(), self.peer_down.clone());
        anyhow::ensure!(c.server_id == self.server_id, "a different computer answered at this address");
        anyhow::ensure!(c.trusted, "this computer is no longer paired");
        Ok(c)
    }

    pub fn close(&self) {
        self.endpoint.close(0u32.into(), b"bye");
    }
}

/// Execute `plan` with the local folder as the left side and `share` as the right.
pub async fn execute_remote(
    session: Arc<RemoteSession>, share: String, plan: Arc<SyncPlan>, local_root: &Path, remote: Arc<TreeSnapshot>,
    control: RunControl, progress: Arc<Progress>,
) -> ExecReport {
    let mut report = ExecReport::default();
    let (mut dirs, mut files, mut deletes) = (vec![], vec![], vec![]);
    for a in plan.executable().cloned() {
        match a.kind {
            ActionKind::CreateDir => dirs.push(a),
            ActionKind::CopyNew | ActionKind::Overwrite => files.push(a),
            _ => deletes.push(a),
        }
    }
    simple(&session, &share, &dirs, local_root, &control, &progress, &mut report).await;
    let files = Arc::new(files);
    let next = Arc::new(AtomicUsize::new(0));
    let shared = Arc::new(parking_lot::Mutex::new(std::mem::take(&mut report)));
    let large = Arc::new(tokio::sync::Semaphore::new(LARGE_AT_ONCE));
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..STREAMS.min(files.len()) {
        let (session, share, files, next, shared, control, progress, remote, root) = (
            session.clone(), share.clone(), files.clone(), next.clone(), shared.clone(), control.clone(), progress.clone(), remote.clone(), local_root.to_path_buf());
        let large = large.clone();
        tasks.spawn(async move {
            let mut client: Option<Client<BiStream>> = None;
            while let Some(a) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                if !wait(&control).await { return; }
                let _turn = if a.size >= LARGE_FILE { large.acquire().await.ok() } else { None };
                if !wait(&control).await { return; }
                progress.begin(&a.rel);
                let mut attempt = 0;
                let res = loop {
                    let r = tokio::select! {
                        r = one(&session, &mut client, &share, a, &root, &remote, &control, &progress) => r,
                        // A low bandwidth limit must not delay Cancel.
                        _ = cancelled(&control) => Err(anyhow::anyhow!("cancelled")),
                    };
                    match r {
                        Ok(n) => break Ok(n),
                        Err(e) => {
                            client = None; // the stream may be out of step
                            let lost = session.conn.lock().await.close_reason().is_some();
                            attempt += 1;
                            if control.is_cancelled() || !lost || attempt > RETRIES { break Err(e); }
                            tokio::time::sleep(Duration::from_secs(1 << attempt.min(4))).await;
                        }
                    }
                };
                progress.end(&a.rel);
                let mut r = shared.lock();
                match res {
                    Ok(n) => { r.copied += 1; r.bytes += n; progress.inc_file(); }
                    Err(_) if control.is_cancelled() => return,
                    Err(e) => { progress.inc_error(); r.errors.push(ExecError { rel: a.rel.clone(), message: e.to_string() }); }
                }
            }
        });
    }
    while tasks.join_next().await.is_some() {}
    let mut report = std::mem::take(&mut *shared.lock());
    if !report.errors.is_empty() && !deletes.is_empty() {
        report.errors.push(ExecError { rel: String::new(), message: format!("{} deletion(s) skipped because some files could not be copied", deletes.len()) });
    } else if !control.is_cancelled() {
        simple(&session, &share, &deletes, local_root, &control, &progress, &mut report).await;
    }
    report.cancelled = control.is_cancelled();
    report
}

async fn cancelled(c: &RunControl) {
    while !c.is_cancelled() { tokio::time::sleep(Duration::from_millis(100)).await; }
    tokio::time::sleep(Duration::from_millis(500)).await;
}

async fn wait(c: &RunControl) -> bool {
    while c.is_paused() && !c.is_cancelled() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    !c.is_cancelled()
}

#[allow(clippy::too_many_arguments)]
async fn one(
    session: &RemoteSession, slot: &mut Option<Client<BiStream>>, share: &str, a: &Action, root: &Path, remote: &TreeSnapshot,
    control: &RunControl, progress: &Progress,
) -> anyhow::Result<u64> {
    if slot.is_none() { *slot = Some(session.client().await?); }
    let client = slot.as_mut().unwrap();
    let local = safe_join(root, &a.rel)?;
    let counted = AtomicU64::new(0);
    let mut tick = |n: u64| {
        counted.fetch_add(n, Ordering::Relaxed);
        progress.add_bytes(n);
        // Blocking here stops reading, so flow control also pauses the sender.
        if control.is_paused() { tokio::task::block_in_place(|| control.wait_if_paused()) } else { !control.is_cancelled() }
    };
    let r = match a.direction {
        Direction::LeftToRight => client.put_file(share, &a.rel, &local, &mut tick).await,
        Direction::RightToLeft => match remote.entries.get(&a.rel) {
            Some(e) => client.get_file(share, e, &local, &mut tick).await,
            None => Err(anyhow::anyhow!("missing from the remote listing")),
        },
    };
    if r.is_err() { progress.sub_bytes(counted.load(Ordering::Relaxed)); }
    r
}

/// Folder creation and deletions, in plan order.
async fn simple(session: &RemoteSession, share: &str, actions: &[Action], root: &Path, control: &RunControl, progress: &Progress, report: &mut ExecReport) {
    let mut client = None;
    for a in actions {
        if !wait(control).await { return; }
        let make = a.kind == ActionKind::CreateDir;
        let r: anyhow::Result<()> = async {
            if a.direction == Direction::LeftToRight {
                if client.is_none() { client = Some(session.client().await?); }
                let c = client.as_mut().unwrap();
                if make { c.make_dir(share, &a.rel).await } else { c.delete(share, &a.rel).await }
            } else {
                let p = safe_join(root, &a.rel)?;
                tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                    if make { std::fs::create_dir_all(p)?; } else if p.symlink_metadata().is_ok() { trash::delete(p)?; }
                    Ok(())
                }).await?
            }
        }.await;
        match r {
            Ok(()) => { progress.inc_file(); if make { report.dirs_created += 1 } else { report.deleted += 1 } }
            Err(e) => { client = None; progress.inc_error(); report.errors.push(ExecError { rel: a.rel.clone(), message: e.to_string() }); }
        }
    }
}
