//! Background jobs: scanning, planning, syncing, networking and updates all run
//! off the UI thread and report back through a channel.

use crossbeam_channel::Sender;
use janus_core::compare;
use janus_core::model::*;
use janus_core::progress::{Progress, RunControl};
use janus_core::scan::{scan, ScanOptions};
use janus_remote::identity::{DeviceId, Identity};
use janus_remote::limit::Limits;
use janus_remote::pairing::{default_known_hosts_path, TrustStore, TrustedDevice};
use janus_remote::protocol::ShareInfo;
use janus_remote::session::{now_unix, HostContext};
use janus_remote::sync::{execute_remote, RemoteSession};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

/// Where a panel's files live.
#[derive(Clone)]
pub enum Source {
    Local(PathBuf),
    Remote { session: Arc<RemoteSession>, share: String, writable: bool },
}

pub enum Event {
    Scanned { side: Side, snapshot: Arc<TreeSnapshot>, complete: bool, note: String },
    ScanFailed(Side, String),
    Planned(SyncPlan),
    PlanFailed(String),
    Finished { report: janus_core::execute::ExecReport },
    Connected(Arc<RemoteSession>, Vec<ShareInfo>),
    ConnectFailed(String),
    Hosting(quinn::Endpoint, String),
    HostFailed(String),
    Update(Result<Option<String>, String>),
    Updated(Result<(), String>),
    Addresses(Vec<(std::net::Ipv4Addr, bool)>, Option<std::net::Ipv4Addr>),
    ChatBot(Option<String>),
}

/// Channel to the UI that also wakes it up.
#[derive(Clone)]
pub struct Tx(pub Sender<Event>, pub egui::Context);
impl Tx {
    pub fn send(&self, e: Event) {
        let _ = self.0.send(e);
        self.1.request_repaint();
    }
}

async fn read_side(src: &Source, hash: bool) -> Result<(TreeSnapshot, bool, String), String> {
    match src {
        Source::Local(root) => {
            let root = root.clone();
            let r = tokio::task::spawn_blocking(move || scan(&root, ScanOptions { hash, include_hidden: true }, Default::default()))
                .await.map_err(|e| e.to_string())?;
            let note = r.errors.first().map(|e| format!("{} item(s) unreadable, first: {}: {}", r.errors.len(), e.path.display(), e.message)).unwrap_or_default();
            Ok((r.snapshot, r.complete, note))
        }
        Source::Remote { session, share, .. } => {
            let mut c = session.client().await.map_err(|e| e.to_string())?;
            c.scan(share, hash).await.map_err(|e| e.to_string())
        }
    }
}

async fn scan_and_report(tx: &Tx, side: Side, src: &Source, hash: bool) -> Option<(Arc<TreeSnapshot>, bool)> {
    match read_side(src, hash).await {
        Ok((s, complete, note)) => {
            let snapshot = Arc::new(s);
            let (ctx, names, place) = (tx.1.clone(), snapshot.clone(), match src {
                Source::Local(p) => p.display().to_string(),
                Source::Remote { session, share, .. } => format!("{} {share}", session.server_name),
            });
            tokio::task::spawn_blocking(move || crate::fonts::ensure(&ctx, names.entries.keys().map(String::as_str).chain([place.as_str()])));
            tx.send(Event::Scanned { side, snapshot: snapshot.clone(), complete, note });
            Some((snapshot, complete))
        }
        Err(e) => {
            tx.send(Event::ScanFailed(side, e));
            None
        }
    }
}

pub fn start_scan(rt: &tokio::runtime::Runtime, tx: Tx, side: Side, src: Source) {
    rt.spawn(async move { scan_and_report(&tx, side, &src, false).await });
}

/// Scan both sides fresh (in parallel), then plan. A plan is never made from an
/// old listing.
pub fn start_compare(rt: &tokio::runtime::Runtime, tx: Tx, left: Source, right: Source, mode: SyncMode, dir: Direction, opts: CompareOptions) {
    rt.spawn(async move {
        let h = opts.exact_content;
        let (l, r) = tokio::join!(scan_and_report(&tx, Side::Left, &left, h), scan_and_report(&tx, Side::Right, &right, h));
        let (Some((l, lc)), Some((r, rc))) = (l, r) else {
            return tx.send(Event::PlanFailed("One side could not be read".into()));
        };
        let plan = tokio::task::spawn_blocking(move || {
            let prev = janus_core::state::load(&l.root, &r.root).map(|s| s.last_sync);
            compare::plan((&l, lc), (&r, rc), mode, dir, prev.as_ref(), &opts)
        }).await.unwrap_or_else(|e| Err(e.to_string()));
        tx.send(plan.map_or_else(Event::PlanFailed, Event::Planned));
    });
}

#[allow(clippy::too_many_arguments)]
pub fn start_execute(rt: &tokio::runtime::Runtime, tx: Tx, plan: SyncPlan, left: Source, right: Source, right_snap: Arc<TreeSnapshot>, opts: CompareOptions, control: RunControl, progress: Arc<Progress>) {
    rt.spawn(async move {
        let mode = plan.mode;
        let Source::Local(lroot) = left.clone() else { return };
        let report = match right.clone() {
            Source::Local(rroot) => tokio::task::spawn_blocking(move || janus_core::execute::execute(&plan, &lroot, &rroot, control, progress)).await.unwrap_or_default(),
            Source::Remote { session, share, .. } => execute_remote(session, share, Arc::new(plan), &lroot, right_snap, control, progress).await,
        };
        tx.send(Event::Finished { report });
        let (l, r) = tokio::join!(scan_and_report(&tx, Side::Left, &left, false), scan_and_report(&tx, Side::Right, &right, false));
        // Remember what is now identical, so two-way can recognise deletions.
        if let (SyncMode::TwoWay, Some((l, true)), Some((r, true))) = (mode, l, r) {
            let opts = CompareOptions { exact_content: false, ..opts };
            let _ = janus_core::state::save(&janus_core::state::SyncState {
                left_root: l.root.clone(), right_root: r.root.clone(), last_sync: compare::synced_base(&l, &r, &opts),
            });
        }
    });
}

pub fn connect(rt: &tokio::runtime::Runtime, tx: Tx, addr: String, code: Option<String>, id: Identity, name: String, limits: Arc<Limits>) {
    rt.spawn(async move {
        let path = default_known_hosts_path();
        let mut known = TrustStore::load(&path);
        let r: anyhow::Result<_> = async {
            let s = RemoteSession::connect(&addr, id, &name, code.as_deref(), limits, |d: &DeviceId| known.is_trusted(d)).await?;
            known.trust(TrustedDevice { id: s.server_id, name: s.server_name.clone(), paired_at: now_unix() });
            known.save(&path)?;
            let shares = s.client().await?.list_shares().await?;
            Ok((Arc::new(s), shares))
        }.await;
        tx.send(match r {
            Ok((s, shares)) => Event::Connected(s, shares),
            Err(e) => Event::ConnectFailed(e.to_string()),
        });
    });
}

pub fn start_host(rt: &tokio::runtime::Runtime, tx: Tx, bind: String, ctx: Arc<HostContext>) {
    rt.spawn(async move {
        let r = bind.parse().map_err(anyhow::Error::from).and_then(janus_remote::transport::quic::server_endpoint);
        match r {
            Ok(ep) => {
                let addr = ep.local_addr().map(|a| a.to_string()).unwrap_or(bind);
                tx.send(Event::Hosting(ep.clone(), addr));
                janus_remote::transport::quic::serve(ep, ctx).await;
            }
            Err(e) => tx.send(Event::HostFailed(e.to_string())),
        }
    });
}
