//! The Janus application: dual-panel UI, preview, live status and remote panel.

use crate::theme;
use crate::util::{human_bytes, human_duration, human_throughput};
use crate::worker::{self, RemoteCommand, RemoteHandle, Side, WorkerEvent};
use crossbeam_channel::{Receiver, Sender};
use egui::{Align, Color32, Layout, RichText, Rounding, Stroke};
use egui_extras::{Column, TableBuilder};
use std::path::PathBuf;
use std::sync::Arc;
use janus_core::model::{ActionKind, CompareOptions, Direction, SyncMode, SyncPlan, TreeSnapshot};
use janus_core::progress::{Progress, RunControl};
use janus_remote::identity::{fingerprint, Identity};
use janus_remote::pairing::{default_trust_path, PairingManager, TrustStore};
use janus_remote::permissions::Access;
use janus_remote::protocol::ShareInfo;
use janus_remote::session::HostContext;

/// What a panel is currently showing.
#[derive(Clone)]
enum PanelSource {
    Empty,
    Local(PathBuf),
    Remote { share: String },
}

struct PanelState {
    source: PanelSource,
    snapshot: TreeSnapshot,
    scanning: bool,
    complete: bool,
    errors: Vec<String>,
    filter: String,
}

impl PanelState {
    fn new() -> Self {
        Self {
            source: PanelSource::Empty,
            snapshot: TreeSnapshot::new(PathBuf::new()),
            scanning: false,
            complete: true,
            errors: Vec::new(),
            filter: String::new(),
        }
    }

    fn title(&self) -> String {
        match &self.source {
            PanelSource::Empty => "No folder selected".into(),
            PanelSource::Local(p) => p.display().to_string(),
            PanelSource::Remote { share } => format!("Remote: {share}"),
        }
    }

    fn local_root(&self) -> Option<PathBuf> {
        match &self.source {
            PanelSource::Local(p) => Some(p.clone()),
            _ => None,
        }
    }
}

struct ExecState {
    progress: Arc<Progress>,
    control: RunControl,
    running: bool,
}

/// Remote connection UI state.
struct RemoteState {
    addr: String,
    code: String,
    handle: Option<RemoteHandle>,
    connected_name: Option<String>,
    connected_device: Option<String>,
    shares: Vec<ShareInfo>,
    selected_share: Option<String>,
    status: String,
}

impl Default for RemoteState {
    fn default() -> Self {
        Self {
            addr: "127.0.0.1:9777".into(),
            code: String::new(),
            handle: None,
            connected_name: None,
            connected_device: None,
            shares: Vec::new(),
            selected_share: None,
            status: String::new(),
        }
    }
}

/// Host (server) UI state. The `HostContext` is shared with the serving task
/// through an `Arc`; shares, the trust store and the pairing manager all live
/// behind interior mutability so the UI can change them while the host runs.
struct HostState {
    ctx: Option<Arc<HostContext>>,
    running: bool,
    bind_addr: String,
    listen_addr: Option<String>,
    status: String,
    active_code: Option<String>,
    new_share_name: String,
    new_share_rw: bool,
    show_window: bool,
}

impl Default for HostState {
    fn default() -> Self {
        Self {
            ctx: None,
            running: false,
            bind_addr: "0.0.0.0:9777".into(),
            listen_addr: None,
            status: String::new(),
            active_code: None,
            new_share_name: String::new(),
            new_share_rw: false,
            show_window: false,
        }
    }
}

pub struct JanusApp {
    rt: tokio::runtime::Runtime,
    identity: Identity,
    device_name: String,
    tx: Sender<WorkerEvent>,
    rx: Receiver<WorkerEvent>,

    left: PanelState,
    right: PanelState,

    mode: SyncMode,
    direction: Direction,
    exact_content: bool,
    mtime_tolerance: i64,

    plan: Option<SyncPlan>,
    exec: Option<ExecState>,
    last_summary: Option<String>,
    logs: Vec<String>,

    remote: RemoteState,
    host: HostState,
    show_preview: bool,
    tray_state: &'static str,
}

impl JanusApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::apply(&cc.egui_ctx);
        // Optional manual UI scale override (useful on unusual DPI setups):
        // set JANUS_UI_SCALE=1.0 to pin logical points to physical pixels.
        if let Ok(s) = std::env::var("JANUS_UI_SCALE") {
            if let Ok(v) = s.parse::<f32>() {
                if v > 0.2 && v < 4.0 {
                    cc.egui_ctx.set_pixels_per_point(v);
                }
            }
        }
        egui_extras::install_image_loaders(&cc.egui_ctx);
        let (tx, rx) = crossbeam_channel::unbounded();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let identity = Identity::load_or_create(&janus_remote::identity::default_identity_path())
            .unwrap_or_else(|_| Identity::generate());
        let device_name = hostname();

        // Optionally preload panels from the environment (handy for demos/tests).
        let mut left = PanelState::new();
        let mut right = PanelState::new();
        if let Ok(p) = std::env::var("JANUS_LEFT") {
            let path = PathBuf::from(&p);
            left.source = PanelSource::Local(path.clone());
            worker::start_scan(tx.clone(), Side::Left, path, false);
        }
        if let Ok(p) = std::env::var("JANUS_RIGHT") {
            let path = PathBuf::from(&p);
            right.source = PanelSource::Local(path.clone());
            worker::start_scan(tx.clone(), Side::Right, path, false);
        }

        Self {
            rt,
            identity,
            device_name,
            tx,
            rx,
            left,
            right,
            mode: SyncMode::OneWayUpdate,
            direction: Direction::LeftToRight,
            exact_content: false,
            mtime_tolerance: 2,
            plan: None,
            exec: None,
            last_summary: None,
            logs: Vec::new(),
            remote: RemoteState::default(),
            host: HostState::default(),
            show_preview: false,
            tray_state: "idle",
        }
    }

    fn opts(&self) -> CompareOptions {
        CompareOptions {
            mtime_tolerance_secs: self.mtime_tolerance,
            exact_content: self.exact_content,
        }
    }

    fn log(&mut self, s: impl Into<String>) {
        let s = s.into();
        self.logs.push(s);
        if self.logs.len() > 500 {
            self.logs.drain(0..self.logs.len() - 500);
        }
    }

    fn pick_folder(&mut self, side: Side) {
        if let Some(dir) = rfd::FileDialog::new().pick_folder() {
            match side {
                Side::Left => self.left.source = PanelSource::Local(dir.clone()),
                Side::Right => self.right.source = PanelSource::Local(dir.clone()),
            }
            worker::start_scan(self.tx.clone(), side, dir, false);
            self.plan = None;
        }
    }

    fn rescan(&mut self, side: Side) {
        let root = match side {
            Side::Left => self.left.local_root(),
            Side::Right => self.right.local_root(),
        };
        if let Some(root) = root {
            worker::start_scan(self.tx.clone(), side, root, self.exact_content);
            self.plan = None;
        }
    }

    fn compare(&mut self) {
        if self.left.snapshot.entries.is_empty() && self.left.local_root().is_none() {
            self.log("Select a left folder first");
            return;
        }
        worker::start_plan(
            self.tx.clone(),
            self.left.snapshot.clone(),
            self.right.snapshot.clone(),
            self.mode,
            self.direction,
            self.opts(),
        );
    }

    fn run_sync(&mut self) {
        let Some(plan) = self.plan.clone() else { return };
        if plan.has_conflicts() {
            self.log("Resolve conflicts before syncing (two-way)");
        }
        let (Some(l), Some(r)) = (self.left.local_root(), self.right.local_root()) else {
            self.log("Both panels must be local folders for a local sync");
            return;
        };
        worker::start_execute(self.tx.clone(), plan, l, r);
        self.tray_state = "syncing";
    }

    fn connect_remote(&mut self) {
        let addr = self.remote.addr.clone();
        let code = if self.remote.code.trim().is_empty() {
            None
        } else {
            Some(self.remote.code.clone())
        };
        let handle = worker::connect_remote(
            &self.rt,
            self.tx.clone(),
            addr,
            code,
            self.identity.clone(),
            self.device_name.clone(),
        );
        self.remote.handle = Some(handle);
        self.remote.status = "Connecting…".into();
    }

    /// Cleanly tear down the active remote connection.
    fn disconnect_remote(&mut self) {
        if let Some(h) = &self.remote.handle {
            let _ = h.cmd_tx.send(RemoteCommand::Disconnect);
        }
        self.remote.handle = None;
        self.remote.connected_name = None;
        self.remote.connected_device = None;
        self.remote.shares.clear();
        self.remote.selected_share = None;
        self.remote.status = "Disconnected".into();
    }

    /// Build the shared host context (identity, shares, trust store, pairing),
    /// then start the serving task. Idempotent once running.
    fn start_host(&mut self) {
        if self.host.running {
            return;
        }
        let mut ctx = HostContext::new(self.identity.clone(), self.device_name.clone());
        // Persist pairings to disk and load any previously trusted devices.
        let trust_path = default_trust_path();
        if let Some(parent) = trust_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        ctx.trust = parking_lot::Mutex::new(TrustStore::load(&trust_path));
        ctx.trust_path = Some(trust_path);
        ctx.pairing = Arc::new(PairingManager::new(Default::default()));
        let ctx = Arc::new(ctx);
        self.host.ctx = Some(ctx.clone());
        worker::start_host(&self.rt, self.tx.clone(), self.host.bind_addr.clone(), ctx);
        self.host.status = "Starting host…".into();
    }

    /// Pick a folder and expose it as a named share with the chosen access.
    fn add_share(&mut self) {
        let Some(ctx) = self.host.ctx.clone() else { return };
        if let Some(dir) = rfd::FileDialog::new().pick_folder() {
            let name = if self.host.new_share_name.trim().is_empty() {
                dir.file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "share".into())
            } else {
                self.host.new_share_name.trim().to_string()
            };
            let access = if self.host.new_share_rw { Access::ReadWrite } else { Access::ReadOnly };
            ctx.shares.lock().add(&name, dir.clone(), access);
            self.log(format!("Sharing '{name}' → {} ({})", dir.display(),
                if self.host.new_share_rw { "read/write" } else { "read-only" }));
            self.host.new_share_name.clear();
        }
    }

    /// Generate a fresh single-use pairing code valid for a short window.
    fn generate_code(&mut self) {
        if let Some(ctx) = &self.host.ctx {
            let code = ctx.pairing.start();
            self.host.active_code = Some(PairingManager::display(&code));
            self.log("Generated a pairing code (valid ~2 min, single use)");
        }
    }

    fn handle_events(&mut self, ctx: &egui::Context) {
        for ev in worker::drain(&self.rx) {
            match ev {
                WorkerEvent::ScanStarted(side) => match side {
                    Side::Left => self.left.scanning = true,
                    Side::Right => self.right.scanning = true,
                },
                WorkerEvent::ScanDone { side, snapshot, errors, complete } => {
                    let p = match side {
                        Side::Left => &mut self.left,
                        Side::Right => &mut self.right,
                    };
                    p.scanning = false;
                    p.snapshot = snapshot;
                    p.errors = errors;
                    p.complete = complete;
                    let n = p.snapshot.file_count();
                    let b = p.snapshot.total_bytes();
                    self.log(format!("Scanned {:?}: {} files, {}", side, n, human_bytes(b)));
                }
                WorkerEvent::PlanReady(plan) => {
                    self.log(format!(
                        "Plan: {} new, {} overwrite, {} delete, {} conflicts",
                        plan.count(ActionKind::CopyNew),
                        plan.count(ActionKind::Overwrite),
                        plan.count(ActionKind::Delete) + plan.count(ActionKind::DeleteDir),
                        plan.count(ActionKind::Conflict),
                    ));
                    self.plan = Some(plan);
                    self.show_preview = true;
                }
                WorkerEvent::ExecStarted { progress, control } => {
                    self.exec = Some(ExecState { progress, control, running: true });
                }
                WorkerEvent::ExecDone { copied, deleted, bytes, errors, cancelled } => {
                    if let Some(e) = &mut self.exec {
                        e.running = false;
                    }
                    self.tray_state = if !errors.is_empty() { "warning" } else { "synced" };
                    let summary = if cancelled {
                        format!("Cancelled after {copied} files ({})", human_bytes(bytes))
                    } else {
                        format!("Done: {copied} copied, {deleted} deleted, {} ({} errors)", human_bytes(bytes), errors.len())
                    };
                    self.log(summary.clone());
                    for e in &errors {
                        self.log(format!("  error: {e}"));
                    }
                    self.last_summary = Some(summary);
                    // refresh both sides
                    self.rescan(Side::Left);
                    self.rescan(Side::Right);
                    self.plan = None;
                }
                WorkerEvent::Log(s) => self.log(s),
                WorkerEvent::RemoteConnected { name, trusted, device_hex } => {
                    self.remote.connected_name = Some(name.clone());
                    self.remote.connected_device = Some(device_hex);
                    self.remote.status = format!("Connected to {name} ({})", if trusted { "trusted" } else { "paired" });
                    // immediately list shares
                    if let Some(h) = &self.remote.handle {
                        let _ = h.cmd_tx.send(RemoteCommand::ListShares);
                    }
                }
                WorkerEvent::RemoteShares(shares) => {
                    self.remote.shares = shares;
                    self.remote.status = format!("{} share(s) available", self.remote.shares.len());
                }
                WorkerEvent::RemoteScanDone { snapshot, complete } => {
                    self.right.source = PanelSource::Remote {
                        share: self.remote.selected_share.clone().unwrap_or_default(),
                    };
                    self.right.snapshot = snapshot;
                    self.right.complete = complete;
                    self.log(format!("Remote scan: {} files", self.right.snapshot.file_count()));
                }
                WorkerEvent::RemoteError(e) => {
                    self.remote.status = format!("Error: {e}");
                    self.tray_state = "warning";
                    self.log(format!("Remote error: {e}"));
                }
                WorkerEvent::RemoteSyncDone { copied, bytes, errors } => {
                    self.tray_state = if errors.is_empty() { "synced" } else { "warning" };
                    let s = format!("Remote sync: {copied} files, {} ({} errors)", human_bytes(bytes), errors.len());
                    self.log(s.clone());
                    self.last_summary = Some(s);
                    self.rescan(Side::Left);
                }
                WorkerEvent::HostStarted { addr } => {
                    self.host.running = true;
                    self.host.listen_addr = Some(addr.clone());
                    self.host.status = format!("Hosting on {addr}");
                    self.log(format!("Host listening on {addr}"));
                }
                WorkerEvent::HostError(e) => {
                    self.host.running = false;
                    self.host.status = format!("Host error: {e}");
                    self.log(format!("Host error: {e}"));
                }
            }
        }
        // keep animating while work is in progress
        if self.left.scanning || self.right.scanning || self.exec.as_ref().map(|e| e.running).unwrap_or(false) {
            ctx.request_repaint_after(std::time::Duration::from_millis(80));
        }
    }
}

fn hostname() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "This device".into())
}

impl eframe::App for JanusApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_events(ctx);

        self.top_bar(ctx);
        self.status_bar(ctx);
        if self.show_preview {
            self.preview_window(ctx);
        }
        if self.host.show_window {
            self.host_window(ctx);
        }
        self.central(ctx);
    }
}

// ---- UI building blocks (separate impl block for readability) ----
impl JanusApp {
    fn top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("top")
            .frame(egui::Frame::default().fill(theme::PANEL).inner_margin(egui::Margin::symmetric(14.0, 10.0)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    // Brand mark
                    ui.label(RichText::new("◆").size(22.0).color(theme::CORAL));
                    ui.add_space(2.0);
                    ui.label(RichText::new("JANUS").size(20.0).strong().color(theme::TEXT));
                    ui.label(RichText::new("file sync").size(12.0).color(theme::TEXT_DIM));
                    ui.add_space(18.0);

                    // Mode selector as segmented buttons
                    ui.label(RichText::new("Mode").color(theme::TEXT_DIM).small());
                    self.mode_button(ui, SyncMode::OneWayUpdate, "Update");
                    self.mode_button(ui, SyncMode::Mirror, "Mirror");
                    self.mode_button(ui, SyncMode::TwoWay, "Two-way");

                    ui.add_space(14.0);
                    if self.mode != SyncMode::TwoWay {
                        ui.label(RichText::new("Direction").color(theme::TEXT_DIM).small());
                        let (arrow, _) = match self.direction {
                            Direction::LeftToRight => ("→", 0),
                            Direction::RightToLeft => ("←", 1),
                        };
                        if ui.add(egui::Button::new(RichText::new(arrow).size(16.0)).fill(theme::PANEL_ALT)).clicked() {
                            self.direction = self.direction.flipped();
                        }
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        // Primary actions
                        let can_run = self.plan.as_ref().map(|p| !p.executable().collect::<Vec<_>>().is_empty()).unwrap_or(false)
                            && !self.exec.as_ref().map(|e| e.running).unwrap_or(false);
                        if accent_button(ui, "Synchronize", theme::CORAL, can_run).clicked() {
                            self.run_sync();
                        }
                        if accent_button(ui, "Compare", theme::VIOLET, true).clicked() {
                            self.compare();
                        }
                        ui.checkbox(&mut self.exact_content, RichText::new("Exact (BLAKE3)").small());
                        ui.add_space(8.0);
                        let host_label = if self.host.running { "🖧 Hosting" } else { "🖧 Host" };
                        let host_col = if self.host.running { theme::AQUA } else { theme::PANEL_ALT };
                        if ui.add(egui::Button::new(RichText::new(host_label).color(theme::TEXT))
                            .fill(host_col).rounding(Rounding::same(8.0))).clicked()
                        {
                            self.host.show_window = !self.host.show_window;
                        }
                    });
                });
            });
    }

    fn mode_button(&mut self, ui: &mut egui::Ui, mode: SyncMode, label: &str) {
        let selected = self.mode == mode;
        let fill = if selected { theme::VIOLET } else { theme::PANEL_ALT };
        let text = if selected { Color32::WHITE } else { theme::TEXT_DIM };
        if ui.add(egui::Button::new(RichText::new(label).color(text)).fill(fill).rounding(Rounding::same(7.0))).clicked() {
            self.mode = mode;
            self.plan = None;
        }
    }

    fn central(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(egui::Frame::default().fill(theme::BG).inner_margin(egui::Margin::same(12.0)))
            .show(ctx, |ui| {
                let avail = ui.available_size();
                let panel_w = (avail.x - 24.0) / 2.0;
                ui.horizontal_top(|ui| {
                    ui.allocate_ui(egui::vec2(panel_w, avail.y), |ui| {
                        self.render_panel(ui, Side::Left);
                    });
                    ui.add_space(8.0);
                    ui.allocate_ui(egui::vec2(panel_w, avail.y), |ui| {
                        self.render_panel(ui, Side::Right);
                    });
                });
            });
    }

    fn render_panel(&mut self, ui: &mut egui::Ui, side: Side) {
        let is_left = side == Side::Left;
        egui::Frame::default()
            .fill(theme::PANEL)
            .rounding(Rounding::same(12.0))
            .stroke(Stroke::new(1.0f32, theme::SEPARATOR))
            .inner_margin(egui::Margin::same(10.0))
            .show(ui, |ui| {
                ui.set_min_height(ui.available_height());
                // Header
                ui.horizontal(|ui| {
                    let (scanning, count, bytes, complete) = {
                        let p = if is_left { &self.left } else { &self.right };
                        (p.scanning, p.snapshot.file_count(), p.snapshot.total_bytes(), p.complete)
                    };
                    ui.label(RichText::new(if is_left { "LEFT" } else { "RIGHT" }).small().color(theme::AQUA).strong());
                    ui.add_space(6.0);
                    if ui.button("📂 Open").clicked() {
                        self.pick_folder(side);
                    }
                    if ui.button("⟳").on_hover_text("Rescan").clicked() {
                        self.rescan(side);
                    }
                    if !is_left {
                        if ui.button("🌐 Remote").on_hover_text("Connect to a remote device").clicked() {
                            self.show_preview = false;
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if scanning {
                            ui.add(egui::Spinner::new().color(theme::AQUA));
                            ui.label(RichText::new("scanning…").small().color(theme::TEXT_DIM));
                        } else {
                            ui.label(RichText::new(format!("{count} files · {}", human_bytes(bytes))).small().color(theme::TEXT_DIM));
                        }
                        if !complete {
                            ui.label(RichText::new("⚠ incomplete").small().color(theme::AMBER));
                        }
                    });
                });
                ui.label(RichText::new({
                    let p = if is_left { &self.left } else { &self.right };
                    p.title()
                }).small().color(theme::TEXT_DIM));
                ui.add_space(4.0);

                // Filter box
                {
                    let p = if is_left { &mut self.left } else { &mut self.right };
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("🔍").small());
                        ui.add(egui::TextEdit::singleline(&mut p.filter).hint_text("filter…").desired_width(f32::INFINITY));
                    });
                }
                ui.add_space(4.0);

                // Remote connection controls for the right panel
                if !is_left && self.right.local_root().is_none() {
                    self.remote_controls(ui);
                    ui.separator();
                }

                // Virtualized file list
                self.render_file_table(ui, side);
            });
    }

    fn render_file_table(&mut self, ui: &mut egui::Ui, side: Side) {
        let is_left = side == Side::Left;
        // Gather filtered rows (rel, size, is_dir).
        let rows: Vec<(String, u64, bool)> = {
            let p = if is_left { &self.left } else { &self.right };
            let f = p.filter.to_lowercase();
            p.snapshot
                .entries
                .values()
                .filter(|e| f.is_empty() || e.rel.to_lowercase().contains(&f))
                .map(|e| (e.rel.clone(), e.size, e.is_dir))
                .collect()
        };
        // Map rel -> action kind for coloring.
        let action_map = self.plan.as_ref().map(|plan| {
            use std::collections::HashMap;
            let mut m: HashMap<&str, ActionKind> = HashMap::new();
            for a in &plan.actions {
                m.insert(a.rel.as_str(), a.kind);
            }
            m
        });

        let text_height = 22.0;
        egui::ScrollArea::vertical()
            .id_salt(if is_left { "left_tbl" } else { "right_tbl" })
            .auto_shrink([false, false])
            .show(ui, |ui| {
                TableBuilder::new(ui)
                    .striped(true)
                    .cell_layout(Layout::left_to_right(Align::Center))
                    .column(Column::remainder().at_least(120.0))
                    .column(Column::auto().at_least(80.0))
                    .header(20.0, |mut header| {
                        header.col(|ui| { ui.label(RichText::new("Name").small().color(theme::TEXT_DIM)); });
                        header.col(|ui| { ui.label(RichText::new("Size").small().color(theme::TEXT_DIM)); });
                    })
                    .body(|body| {
                        body.rows(text_height, rows.len(), |mut row| {
                            let i = row.index();
                            let (rel, size, is_dir) = &rows[i];
                            let kind = action_map.as_ref().and_then(|m| m.get(rel.as_str()).copied());
                            row.col(|ui| {
                                let icon = if *is_dir { "📁" } else { "📄" };
                                let color = kind.map(theme::action_color).unwrap_or(theme::TEXT);
                                ui.label(RichText::new(format!("{icon} {rel}")).color(color));
                            });
                            row.col(|ui| {
                                if *is_dir {
                                    ui.label(RichText::new("—").color(theme::TEXT_DIM).small());
                                } else {
                                    ui.label(RichText::new(human_bytes(*size)).color(theme::TEXT_DIM).small());
                                }
                            });
                        });
                    });
            });
    }

    fn remote_controls(&mut self, ui: &mut egui::Ui) {
        egui::Frame::default()
            .fill(theme::PANEL_ALT)
            .rounding(Rounding::same(8.0))
            .inner_margin(egui::Margin::same(8.0))
            .show(ui, |ui| {
                ui.label(RichText::new("REMOTE DEVICE").small().strong().color(theme::AQUA));
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Address").small());
                    ui.add(egui::TextEdit::singleline(&mut self.remote.addr).desired_width(160.0).hint_text("host:port"));
                    ui.label(RichText::new("Code").small());
                    ui.add(egui::TextEdit::singleline(&mut self.remote.code).desired_width(90.0).hint_text("pairing"));
                    if accent_button(ui, "Connect", theme::VIOLET, self.remote.handle.is_none()).clicked() {
                        self.connect_remote();
                    }
                    if self.remote.handle.is_some() && ui.button("Disconnect").clicked() {
                        self.disconnect_remote();
                    }
                });
                if !self.remote.status.is_empty() {
                    ui.label(RichText::new(&self.remote.status).small().color(theme::TEXT_DIM));
                }
                if !self.remote.shares.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Shares:").small().color(theme::TEXT_DIM));
                        let shares = self.remote.shares.clone();
                        for s in shares {
                            let selected = self.remote.selected_share.as_deref() == Some(s.name.as_str());
                            let fill = if selected { theme::VIOLET } else { theme::PANEL };
                            let label = format!("{} {}", s.name, match s.access {
                                janus_remote::permissions::Access::ReadOnly => "(ro)",
                                janus_remote::permissions::Access::ReadWrite => "(rw)",
                            });
                            if ui.add(egui::Button::new(RichText::new(label).small()).fill(fill)).clicked() {
                                self.remote.selected_share = Some(s.name.clone());
                                if let Some(h) = &self.remote.handle {
                                    let _ = h.cmd_tx.send(RemoteCommand::Scan { share: s.name.clone(), hash: self.exact_content });
                                }
                            }
                        }
                    });
                    if let Some(share) = self.remote.selected_share.clone() {
                        ui.horizontal(|ui| {
                            if accent_button(ui, "Pull differing → Left", theme::CORAL, self.left.local_root().is_some()).clicked() {
                                if let (Some(h), Some(local)) = (&self.remote.handle, self.left.local_root()) {
                                    let _ = h.cmd_tx.send(RemoteCommand::SyncPull {
                                        share: share.clone(),
                                        local_root: local,
                                        opts: self.opts(),
                                        mirror: self.mode == SyncMode::Mirror,
                                    });
                                    self.tray_state = "syncing";
                                }
                            }
                        });
                    }
                }
            });
    }

    fn preview_window(&mut self, ctx: &egui::Context) {
        let Some(plan) = self.plan.clone() else { return };
        let mut open = self.show_preview;
        egui::Window::new(RichText::new("  Preview changes").strong())
            .open(&mut open)
            .default_width(520.0)
            .default_height(420.0)
            .collapsible(true)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    chip(ui, &format!("{} new", plan.count(ActionKind::CopyNew)), theme::AQUA);
                    chip(ui, &format!("{} overwrite", plan.count(ActionKind::Overwrite)), theme::AMBER);
                    chip(ui, &format!("{} delete", plan.count(ActionKind::Delete) + plan.count(ActionKind::DeleteDir)), theme::CORAL);
                    chip(ui, &format!("{} conflict", plan.count(ActionKind::Conflict)), theme::CORAL);
                });
                ui.label(RichText::new(format!("{} to transfer", human_bytes(plan.bytes_to_copy()))).color(theme::TEXT_DIM).small());
                ui.separator();
                let actions: Vec<_> = plan.actions.iter().filter(|a| a.kind != ActionKind::Skip).cloned().collect();
                egui::ScrollArea::vertical().auto_shrink([false, false]).max_height(300.0).show(ui, |ui| {
                    for a in &actions {
                        ui.horizontal(|ui| {
                            let (sym, col) = action_symbol(a.kind);
                            ui.label(RichText::new(sym).color(col).monospace());
                            let dir = match a.direction { Direction::LeftToRight => "→", Direction::RightToLeft => "←" };
                            ui.label(RichText::new(dir).color(theme::TEXT_DIM).small());
                            ui.label(RichText::new(&a.rel).color(theme::TEXT));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(RichText::new(&a.detail).small().color(theme::TEXT_DIM));
                            });
                        });
                    }
                });
                ui.separator();
                ui.horizontal(|ui| {
                    let can_run = !actions.iter().all(|a| a.kind == ActionKind::Conflict) && !self.exec.as_ref().map(|e| e.running).unwrap_or(false);
                    if accent_button(ui, "Run now", theme::CORAL, can_run).clicked() {
                        self.run_sync();
                    }
                    if plan.has_conflicts() {
                        ui.label(RichText::new("⚠ conflicts will be skipped until resolved").small().color(theme::AMBER));
                    }
                });
            });
        self.show_preview = open;
    }

    fn host_window(&mut self, ctx: &egui::Context) {
        let mut open = self.host.show_window;
        egui::Window::new(RichText::new("  Host this device").strong())
            .open(&mut open)
            .default_width(460.0)
            .collapsible(true)
            .show(ctx, |ui| {
                ui.label(RichText::new(
                    "Let another Janus device connect to this one and see only the folders you share.",
                ).small().color(theme::TEXT_DIM));
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("This device:").small().color(theme::TEXT_DIM));
                    ui.label(RichText::new(&self.device_name).small().color(theme::TEXT));
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Fingerprint:").small().color(theme::TEXT_DIM));
                    ui.label(RichText::new(fingerprint(&self.identity.device_id()))
                        .small().monospace().color(theme::AQUA));
                });
                ui.separator();

                // Start / listen controls
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Bind").small());
                    ui.add_enabled(!self.host.running,
                        egui::TextEdit::singleline(&mut self.host.bind_addr).desired_width(150.0));
                    if !self.host.running {
                        if accent_button(ui, "Start hosting", theme::CORAL, true).clicked() {
                            self.start_host();
                        }
                    } else {
                        ui.label(RichText::new("● live").small().color(theme::AQUA).strong());
                    }
                });
                if !self.host.status.is_empty() {
                    ui.label(RichText::new(&self.host.status).small().color(theme::TEXT_DIM));
                }

                if self.host.running {
                    ui.separator();
                    // Pairing code
                    ui.horizontal(|ui| {
                        if accent_button(ui, "Generate pairing code", theme::VIOLET, true).clicked() {
                            self.generate_code();
                        }
                        if let Some(code) = &self.host.active_code {
                            ui.label(RichText::new(code).heading().strong().color(theme::AMBER));
                            if ui.button("⧉").on_hover_text("Copy").clicked() {
                                ui.output_mut(|o| o.copied_text = code.replace('-', ""));
                            }
                        }
                    });
                    ui.label(RichText::new("Share this code with the other device. It is single-use and expires in ~2 minutes.")
                        .small().color(theme::TEXT_DIM));

                    ui.separator();
                    // Shared folders
                    ui.label(RichText::new("SHARED FOLDERS").small().strong().color(theme::AQUA));
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut self.host.new_share_name)
                            .desired_width(130.0).hint_text("share name (optional)"));
                        ui.checkbox(&mut self.host.new_share_rw, RichText::new("writable").small());
                        if accent_button(ui, "📂 Add folder", theme::VIOLET, true).clicked() {
                            self.add_share();
                        }
                    });
                    if let Some(c) = self.host.ctx.clone() {
                        let shares = c.shares.lock().list();
                        if shares.is_empty() {
                            ui.label(RichText::new("No folders shared yet — nothing is exposed by default.")
                                .small().color(theme::TEXT_DIM));
                        } else {
                            let mut to_remove: Option<String> = None;
                            for s in &shares {
                                ui.horizontal(|ui| {
                                    let acc = match s.access {
                                        Access::ReadOnly => ("ro", theme::TEXT_DIM),
                                        Access::ReadWrite => ("rw", theme::AMBER),
                                    };
                                    ui.label(RichText::new(&s.name).color(theme::TEXT).strong());
                                    ui.label(RichText::new(acc.0).small().color(acc.1));
                                    ui.label(RichText::new(s.root.display().to_string()).small().color(theme::TEXT_DIM));
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if ui.button("✖").on_hover_text("Stop sharing").clicked() {
                                            to_remove = Some(s.name.clone());
                                        }
                                    });
                                });
                            }
                            if let Some(name) = to_remove {
                                c.shares.lock().remove(&name);
                                self.log(format!("Stopped sharing '{name}'"));
                            }
                        }
                    }

                    ui.separator();
                    // Paired devices
                    ui.label(RichText::new("PAIRED DEVICES").small().strong().color(theme::AQUA));
                    if let Some(c) = self.host.ctx.clone() {
                        let devices = c.trust.lock().list();
                        if devices.is_empty() {
                            ui.label(RichText::new("None yet.").small().color(theme::TEXT_DIM));
                        } else {
                            let mut revoke: Option<janus_remote::identity::DeviceId> = None;
                            for d in &devices {
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(&d.name).color(theme::TEXT));
                                    ui.label(RichText::new(fingerprint(&d.id)).small().monospace().color(theme::TEXT_DIM));
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if ui.button("Revoke").clicked() {
                                            revoke = Some(d.id);
                                        }
                                    });
                                });
                            }
                            if let Some(id) = revoke {
                                let mut ts = c.trust.lock();
                                ts.revoke(&id);
                                if let Some(p) = &c.trust_path {
                                    let _ = ts.save(p);
                                }
                                self.log("Revoked a paired device");
                            }
                        }
                    }
                }
            });
        self.host.show_window = open;
    }

    fn status_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("status")
            .frame(egui::Frame::default().fill(theme::PANEL).inner_margin(egui::Margin::symmetric(14.0, 8.0)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    // tray-state dot
                    let (dot, label) = match self.tray_state {
                        "syncing" => (theme::AQUA, "Syncing"),
                        "synced" => (theme::AQUA, "Up to date"),
                        "warning" => (theme::AMBER, "Attention"),
                        _ => (theme::TEXT_DIM, "Idle"),
                    };
                    ui.label(RichText::new("●").color(dot));
                    ui.label(RichText::new(label).small().color(theme::TEXT_DIM));
                    ui.separator();

                    if let Some(exec) = &self.exec {
                        let p = &exec.progress;
                        let frac = p.fraction();
                        ui.add(egui::ProgressBar::new(frac)
                            .desired_width(180.0)
                            .fill(theme::CORAL)
                            .text(RichText::new(format!("{:.0}%", frac * 100.0)).small()));
                        ui.label(RichText::new(format!("{} / {}",
                            p.done_files.load(std::sync::atomic::Ordering::Relaxed),
                            p.total_files.load(std::sync::atomic::Ordering::Relaxed))).small().color(theme::TEXT_DIM));
                        ui.label(RichText::new(human_bytes(p.done_bytes.load(std::sync::atomic::Ordering::Relaxed))).small().color(theme::AQUA));
                        ui.separator();
                        ui.label(RichText::new(format!("⚡ {}", human_throughput(p.throughput_bps()))).small().color(theme::AQUA));
                        let eta = p.eta_secs().map(human_duration).unwrap_or_else(|| "—".into());
                        ui.label(RichText::new(format!("ETA {eta}")).small().color(theme::TEXT_DIM));
                        let cur = p.current();
                        if let Some(c) = cur.first() {
                            ui.label(RichText::new(c).small().color(theme::TEXT_DIM).italics());
                        }

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if exec.running {
                                if ui.button("✖ Cancel").clicked() { exec.control.cancel(); }
                                if exec.control.is_paused() {
                                    if ui.button("▶ Resume").clicked() { exec.control.resume(); }
                                } else if ui.button("⏸ Pause").clicked() {
                                    exec.control.pause();
                                }
                            }
                        });
                    } else if let Some(s) = &self.last_summary {
                        ui.label(RichText::new(s).small().color(theme::TEXT));
                    } else {
                        ui.label(RichText::new("Ready").small().color(theme::TEXT_DIM));
                    }
                });
            });
    }
}

fn action_symbol(kind: ActionKind) -> (&'static str, Color32) {
    match kind {
        ActionKind::CopyNew => ("[+]", theme::AQUA),
        ActionKind::Overwrite => ("[~]", theme::AMBER),
        ActionKind::Delete | ActionKind::DeleteDir => ("[-]", theme::CORAL),
        ActionKind::CreateDir => ("[d]", theme::TEXT_DIM),
        ActionKind::Conflict => ("[!]", theme::CORAL),
        ActionKind::Skip => ("[=]", theme::TEXT_DIM),
    }
}

fn accent_button(ui: &mut egui::Ui, label: &str, color: Color32, enabled: bool) -> egui::Response {
    ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(label).color(Color32::WHITE).strong())
            .fill(if enabled { color } else { color.gamma_multiply(0.4) })
            .rounding(Rounding::same(8.0)),
    )
}

fn chip(ui: &mut egui::Ui, label: &str, color: Color32) {
    egui::Frame::default()
        .fill(color.gamma_multiply(0.18))
        .rounding(Rounding::same(10.0))
        .inner_margin(egui::Margin::symmetric(8.0, 3.0))
        .show(ui, |ui| {
            ui.label(RichText::new(label).small().color(color).strong());
        });
}
