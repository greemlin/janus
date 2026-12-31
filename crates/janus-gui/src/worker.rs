//! Background worker: all scanning, planning, executing and remote networking
//! happens off the UI thread. The UI communicates with workers through channels
//! and never blocks on I/O.

use crossbeam_channel::{Receiver, Sender};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use janus_core::model::{Direction, SyncMode, CompareOptions, SyncPlan, TreeSnapshot};
use janus_core::progress::{Progress, RunControl};
use janus_core::scan::{scan, ScanOptions};
use janus_remote::identity::Identity;
use janus_remote::protocol::ShareInfo;
use janus_remote::session::{Client, HostContext};
use janus_remote::transport;

/// Which panel a message refers to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

/// Events emitted by workers back to the UI.
pub enum WorkerEvent {
    ScanStarted(Side),
    ScanDone {
        side: Side,
        snapshot: TreeSnapshot,
        errors: Vec<String>,
        complete: bool,
    },
    PlanReady(SyncPlan),
    ExecStarted {
        progress: Arc<Progress>,
        control: RunControl,
    },
    ExecDone {
        copied: u64,
        deleted: u64,
        bytes: u64,
        errors: Vec<String>,
        cancelled: bool,
    },
    Log(String),
    RemoteConnected {
        name: String,
        trusted: bool,
        device_hex: String,
    },
    RemoteShares(Vec<ShareInfo>),
    RemoteScanDone {
        snapshot: TreeSnapshot,
        complete: bool,
    },
    RemoteError(String),
    RemoteSyncDone {
        copied: u64,
        bytes: u64,
        errors: Vec<String>,
    },
    HostStarted {
        addr: String,
    },
    HostError(String),
}

/// Spawn a local directory scan on a background thread.
pub fn start_scan(tx: Sender<WorkerEvent>, side: Side, root: PathBuf, hash: bool) {
    std::thread::spawn(move || {
        let _ = tx.send(WorkerEvent::ScanStarted(side));
        let opts = ScanOptions { hash, include_hidden: true };
        let res = scan(&root, opts, Arc::new(AtomicBool::new(false)));
        let errors = res.errors.iter().map(|e| format!("{}: {}", e.path.display(), e.message)).collect();
        let _ = tx.send(WorkerEvent::ScanDone {
            side,
            snapshot: res.snapshot,
            errors,
            complete: res.complete,
        });
    });
}

/// Compute a plan on a background thread and send it to the UI.
pub fn start_plan(
    tx: Sender<WorkerEvent>,
    left: TreeSnapshot,
    right: TreeSnapshot,
    mode: SyncMode,
    direction: Direction,
    opts: CompareOptions,
) {
    std::thread::spawn(move || {
        let plan = match mode {
            SyncMode::TwoWay => {
                let prev = janus_core::state::load(&left.root, &right.root).map(|s| s.last_sync);
                janus_core::compare::plan_two_way(&left, &right, prev.as_ref(), &opts)
            }
            m => {
                let (src, dst) = match direction {
                    Direction::LeftToRight => (&left, &right),
                    Direction::RightToLeft => (&right, &left),
                };
                janus_core::compare::plan_one_way(src, dst, direction, m, &opts)
            }
        };
        let _ = tx.send(WorkerEvent::PlanReady(plan));
    });
}

/// Execute a plan on a background thread with live progress + run control.
pub fn start_execute(
    tx: Sender<WorkerEvent>,
    plan: SyncPlan,
    left_root: PathBuf,
    right_root: PathBuf,
) {
    std::thread::spawn(move || {
        let progress = Progress::new(plan.actions.len() as u64, plan.bytes_to_copy());
        let control = RunControl::new();
        let _ = tx.send(WorkerEvent::ExecStarted {
            progress: progress.clone(),
            control: control.clone(),
        });
        let report = janus_core::execute::execute(&plan, &left_root, &right_root, control, progress);
        let errors = report.errors.iter().map(|e| format!("{}: {}", e.rel, e.message)).collect();
        // On a successful two-way run, record new state so future runs can detect deletions.
        if !report.cancelled {
            let l = scan(&left_root, ScanOptions::default(), Arc::new(AtomicBool::new(false)));
            if l.complete {
                let _ = janus_core::state::save(&janus_core::state::SyncState {
                    left_root: left_root.clone(),
                    right_root: right_root.clone(),
                    last_sync: l.snapshot,
                });
            }
        }
        let _ = tx.send(WorkerEvent::ExecDone {
            copied: report.copied,
            deleted: report.deleted,
            bytes: report.bytes,
            errors,
            cancelled: report.cancelled,
        });
    });
}

/// Commands sent to the persistent remote connection task.
pub enum RemoteCommand {
    ListShares,
    Scan { share: String, hash: bool },
    /// Sync differing files from a remote share into a local directory (pull).
    SyncPull {
        share: String,
        local_root: PathBuf,
        opts: CompareOptions,
        mirror: bool,
    },
    Disconnect,
}

/// Handle to a live remote connection.
pub struct RemoteHandle {
    pub cmd_tx: tokio::sync::mpsc::UnboundedSender<RemoteCommand>,
}

/// Connect to a remote host and spawn a task that owns the `Client`. The task
/// pairs if needed, then serves commands until disconnected.
pub fn connect_remote(
    rt: &tokio::runtime::Runtime,
    tx: Sender<WorkerEvent>,
    addr: String,
    pairing_code: Option<String>,
    identity: Identity,
    device_name: String,
) -> RemoteHandle {
    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<RemoteCommand>();
    rt.spawn(async move {
        let stream = match transport::tcp::connect(&addr).await {
            Ok(s) => s,
            Err(e) => {
                let _ = tx.send(WorkerEvent::RemoteError(format!("connect failed: {e}")));
                return;
            }
        };
        let mut client = match Client::connect(stream, &identity, &device_name).await {
            Ok(c) => c,
            Err(e) => {
                let _ = tx.send(WorkerEvent::RemoteError(format!("handshake failed: {e}")));
                return;
            }
        };
        if !client.trusted {
            if let Some(code) = pairing_code {
                if let Err(e) = client.pair(&code).await {
                    let _ = tx.send(WorkerEvent::RemoteError(format!("pairing failed: {e}")));
                    return;
                }
            } else {
                let _ = tx.send(WorkerEvent::RemoteError("not paired; a pairing code is required".into()));
                return;
            }
        }
        let _ = tx.send(WorkerEvent::RemoteConnected {
            name: client.server_name.clone(),
            trusted: client.trusted,
            device_hex: client.server_id.map(|d| d.to_hex()).unwrap_or_default(),
        });

        while let Some(cmd) = cmd_rx.recv().await {
            match cmd {
                RemoteCommand::ListShares => match client.list_shares().await {
                    Ok(shares) => { let _ = tx.send(WorkerEvent::RemoteShares(shares)); }
                    Err(e) => { let _ = tx.send(WorkerEvent::RemoteError(e.to_string())); }
                },
                RemoteCommand::Scan { share, hash } => match client.scan(&share, hash).await {
                    Ok((snap, complete)) => { let _ = tx.send(WorkerEvent::RemoteScanDone { snapshot: snap, complete }); }
                    Err(e) => { let _ = tx.send(WorkerEvent::RemoteError(e.to_string())); }
                },
                RemoteCommand::SyncPull { share, local_root, opts, mirror } => {
                    match remote_sync_pull(&mut client, &share, &local_root, &opts, mirror, &tx).await {
                        Ok((copied, bytes, errors)) => {
                            let _ = tx.send(WorkerEvent::RemoteSyncDone { copied, bytes, errors });
                        }
                        Err(e) => { let _ = tx.send(WorkerEvent::RemoteError(e.to_string())); }
                    }
                }
                RemoteCommand::Disconnect => break,
            }
        }
    });
    RemoteHandle { cmd_tx }
}

/// Pull differing files from a remote share into a local directory.
async fn remote_sync_pull(
    client: &mut Client<tokio::net::TcpStream>,
    share: &str,
    local_root: &std::path::Path,
    opts: &CompareOptions,
    _mirror: bool,
    tx: &Sender<WorkerEvent>,
) -> anyhow::Result<(u64, u64, Vec<String>)> {
    let (remote_snap, complete) = client.scan(share, opts.exact_content).await?;
    if !complete {
        anyhow::bail!("remote scan incomplete; aborting to avoid data loss");
    }
    // Scan local side.
    let local = scan(local_root, ScanOptions { hash: opts.exact_content, include_hidden: true }, Arc::new(AtomicBool::new(false)));
    let plan = janus_core::compare::plan_one_way(
        &remote_snap,
        &local.snapshot,
        Direction::LeftToRight,
        SyncMode::OneWayUpdate,
        opts,
    );
    let mut copied = 0u64;
    let mut bytes = 0u64;
    let mut errors = Vec::new();
    for a in plan.executable() {
        use janus_core::model::ActionKind::*;
        match a.kind {
            CopyNew | Overwrite => {
                let dest = local_root.join(a.rel.replace('/', std::path::MAIN_SEPARATOR_STR));
                match client.get_file(share, &a.rel, &dest).await {
                    Ok(n) => { copied += 1; bytes += n; let _ = tx.send(WorkerEvent::Log(format!("pulled {}", a.rel))); }
                    Err(e) => errors.push(format!("{}: {}", a.rel, e)),
                }
            }
            CreateDir => {
                let _ = std::fs::create_dir_all(local_root.join(&a.rel));
            }
            _ => {}
        }
    }
    Ok((copied, bytes, errors))
}

/// Start serving as a host: bind a TCP listener and serve inbound connections
/// using the shared [`HostContext`]. The context (shares, trust store, pairing
/// manager) stays owned by the UI through the `Arc`, so folders can be shared
/// and pairing codes generated live while the server runs.
pub fn start_host(
    rt: &tokio::runtime::Runtime,
    tx: Sender<WorkerEvent>,
    bind_addr: String,
    ctx: Arc<HostContext>,
) {
    rt.spawn(async move {
        let listener = match tokio::net::TcpListener::bind(&bind_addr).await {
            Ok(l) => l,
            Err(e) => {
                let _ = tx.send(WorkerEvent::HostError(format!("bind {bind_addr} failed: {e}")));
                return;
            }
        };
        let addr = listener
            .local_addr()
            .map(|a| a.to_string())
            .unwrap_or_else(|_| bind_addr.clone());
        let _ = tx.send(WorkerEvent::HostStarted { addr });
        if let Err(e) = transport::tcp::serve(listener, ctx).await {
            let _ = tx.send(WorkerEvent::HostError(format!("host stopped: {e}")));
        }
    });
}

/// Drain all currently-available worker events (non-blocking).
pub fn drain(rx: &Receiver<WorkerEvent>) -> Vec<WorkerEvent> {
    rx.try_iter().collect()
}
