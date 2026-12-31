//! The Janus application: dual-panel UI, preview, live status and remote panel.

use crate::fonts::display;
use crate::theme;
use crate::util::{human_bytes, human_duration, human_throughput};
use crate::worker::{self, Event, Side, Source, Tx};
use crossbeam_channel::Receiver;
use egui::{Align, Color32, Layout, RichText, Rounding, Stroke};
use egui_extras::{Column, TableBuilder};
use std::path::PathBuf;
use std::sync::Arc;
use janus_core::model::{ActionKind, CompareOptions, Direction, SyncMode, SyncPlan, TreeSnapshot};
use janus_core::progress::{Progress, RunControl};
use janus_remote::identity::{fingerprint, Identity};
use janus_remote::limit::Limits;
use janus_remote::pairing::{default_trust_path, PairingManager, TrustStore};
use janus_remote::permissions::Access;
use janus_remote::protocol::ShareInfo;
use janus_remote::session::HostContext;
use janus_remote::sync::RemoteSession;
use std::collections::HashMap;

/// One row of a file list, prepared once per scan or filter change.
struct Row {
    rel: String,
    size: u64,
    is_dir: bool,
}

struct PanelState {
    source: Option<Source>,
    snapshot: Arc<TreeSnapshot>,
    rows: Vec<Row>,
    totals: (usize, u64),
    scanning: bool,
    note: String,
    filter: String,
}

impl PanelState {
    fn new() -> Self {
        Self { source: None, snapshot: Arc::new(TreeSnapshot::new(PathBuf::new())), rows: Vec::new(), totals: (0, 0), scanning: false, note: String::new(), filter: String::new() }
    }

    fn title(&self) -> String {
        match &self.source {
            None => "No folder selected".into(),
            Some(Source::Local(p)) => p.display().to_string(),
            Some(Source::Remote { session, share, writable }) => format!("{} › {share} ({})", session.server_name, if *writable { "read/write" } else { "read-only" }),
        }
    }

    fn set(&mut self, snap: Arc<TreeSnapshot>) {
        self.totals = (snap.file_count(), snap.total_bytes());
        self.snapshot = snap;
        self.refilter();
    }

    fn refilter(&mut self) {
        let f = self.filter.to_lowercase();
        self.rows = self.snapshot.entries.values()
            .filter(|e| f.is_empty() || e.rel.to_lowercase().contains(&f))
            .map(|e| Row { rel: e.rel.clone(), size: e.size, is_dir: e.is_dir }).collect();
    }
}

/// A plan plus lookups the UI needs every frame.
struct PlanView {
    plan: SyncPlan,
    /// Indexes of actions that do something (no identical files).
    visible: Vec<usize>,
    kinds: HashMap<String, ActionKind>,
    runnable: usize,
}

impl PlanView {
    fn new(plan: SyncPlan) -> Self {
        let visible = (0..plan.actions.len()).filter(|i| plan.actions[*i].kind != ActionKind::Skip).collect();
        let kinds = plan.actions.iter().filter(|a| a.kind != ActionKind::Skip).map(|a| (a.rel.clone(), a.kind)).collect();
        let runnable = plan.executable().count();
        Self { plan, visible, kinds, runnable }
    }
}

struct ExecState {
    progress: Arc<Progress>,
    control: RunControl,
    running: bool,
}

/// Remote connection UI state.
#[derive(Default)]
struct RemoteState {
    open: bool,
    addr: String,
    code: String,
    connecting: bool,
    session: Option<Arc<RemoteSession>>,
    shares: Vec<ShareInfo>,
    status: String,
}

/// Host (server) UI state. The `HostContext` is shared with the serving task
/// through an `Arc`; shares, the trust store and the pairing manager all live
/// behind interior mutability so the UI can change them while the host runs.
struct HostState {
    ctx: Option<Arc<HostContext>>,
    running: bool,
    bind_addr: String,
    endpoint: Option<quinn::Endpoint>,
    advertiser: Option<janus_remote::discovery::Advertiser>,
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
            endpoint: None,
            advertiser: None,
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
    tx: Tx,
    rx: Receiver<Event>,
    peers: Arc<parking_lot::Mutex<HashMap<String, janus_remote::discovery::DiscoveredPeer>>>,
    _browser: Option<mdns_sd::ServiceDaemon>,
    exe: PathBuf,
    update: Option<String>,
    updating: bool,
    updated: bool,
    comparing: bool,
    show_log: bool,
    /// Local addresses (true = VPN) and the public one.
    ips: (Vec<(std::net::Ipv4Addr, bool)>, Option<std::net::Ipv4Addr>),
    limits: Arc<Limits>,
    /// Upload and download limits in MB/s; 0 means unlimited.
    limit_mb: (f64, f64),
    show_limits: bool,
    show_chat: bool,
    chat_bot: Option<String>,
    chat_link: Option<String>,
    chat_loading: bool,

    left: PanelState,
    right: PanelState,

    mode: SyncMode,
    direction: Direction,
    exact_content: bool,
    mtime_tolerance: i64,

    plan: Option<PlanView>,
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
        let tx = Tx(tx, cc.egui_ctx.clone());
        let peers = Arc::new(parking_lot::Mutex::new(HashMap::new()));
        let wake = cc.egui_ctx.clone();
        let browser = janus_remote::discovery::watch(peers.clone(), move || wake.request_repaint()).ok();
        let utx = tx.clone();
        // Janus may stay open for days: keep looking for updates and address changes.
        std::thread::spawn(move || loop {
            utx.send(Event::Update(crate::update::check()));
            std::thread::sleep(std::time::Duration::from_secs(6 * 3600));
        });
        let itx = tx.clone();
        std::thread::spawn(move || {
            let mut last = crate::net::local_ips();
            loop {
                std::thread::sleep(std::time::Duration::from_secs(30));
                let now = crate::net::local_ips();
                if now != last { find_addresses(itx.clone()); last = now; }
            }
        });
        find_addresses(tx.clone());
        let limit_mb = load_limits();
        let limits = Arc::new(Limits::default());
        set_limits(&limits, limit_mb);
        let rt = tokio::runtime::Builder::new_multi_thread()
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
            left.source = Some(Source::Local(path.clone()));
            worker::start_scan(&rt, tx.clone(), Side::Left, Source::Local(path));
        }
        if let Ok(p) = std::env::var("JANUS_RIGHT") {
            let path = PathBuf::from(&p);
            right.source = Some(Source::Local(path.clone()));
            worker::start_scan(&rt, tx.clone(), Side::Right, Source::Local(path));
        }

        Self {
            rt,
            identity,
            device_name,
            tx,
            rx,
            peers,
            _browser: browser,
            exe: std::env::current_exe().unwrap_or_default(),
            update: None,
            updating: false,
            updated: false,
            comparing: false,
            show_log: false,
            ips: (crate::net::local_ips(), None),
            limits,
            limit_mb,
            show_limits: false,
            show_chat: false,
            chat_bot: None,
            chat_link: None,
            chat_loading: false,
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

    fn panel(&mut self, side: Side) -> &mut PanelState {
        match side { Side::Left => &mut self.left, Side::Right => &mut self.right }
    }

    /// What the user calls this side: never "left" or "right".
    fn side_name(&self, side: Side) -> String {
        match (side, &self.right.source) {
            (Side::Left, _) => "This computer".into(),
            (_, Some(Source::Remote { session, .. })) => session.server_name.clone(),
            _ => "Second folder".into(),
        }
    }

    fn busy(&self) -> bool {
        self.comparing || self.exec.as_ref().is_some_and(|e| e.running)
    }

    fn set_source(&mut self, side: Side, src: Source) {
        let p = self.panel(side);
        p.source = Some(src);
        p.set(Arc::new(TreeSnapshot::new(PathBuf::new())));
        self.rescan(side);
    }

    fn pick_folder(&mut self, side: Side) {
        if let Some(dir) = rfd::FileDialog::new().pick_folder() {
            self.set_source(side, Source::Local(dir));
        }
    }

    fn rescan(&mut self, side: Side) {
        self.plan = None;
        let p = self.panel(side);
        if let Some(src) = p.source.clone() {
            p.scanning = true;
            worker::start_scan(&self.rt, self.tx.clone(), side, src);
        }
    }

    fn compare(&mut self) {
        let (Some(l), Some(r)) = (self.left.source.clone(), self.right.source.clone()) else {
            self.last_summary = Some("Choose a folder on both sides first".into());
            return;
        };
        self.plan = None;
        self.comparing = true;
        self.left.scanning = true;
        self.right.scanning = true;
        worker::start_compare(&self.rt, self.tx.clone(), l, r, self.mode, self.direction, self.opts());
    }

    fn run_sync(&mut self) {
        if self.busy() { return }
        let (Some(l), Some(r)) = (self.left.source.clone(), self.right.source.clone()) else { return };
        let Some(v) = self.plan.take() else { return };
        self.show_preview = false;
        let progress = Progress::new(v.runnable as u64, v.plan.bytes_to_copy());
        let control = RunControl::new();
        self.exec = Some(ExecState { progress: progress.clone(), control: control.clone(), running: true });
        self.tray_state = "syncing";
        worker::start_execute(&self.rt, self.tx.clone(), v.plan, l, r, self.right.snapshot.clone(), self.opts(), control, progress);
    }

    fn connect_remote(&mut self, addr: String) {
        let code = Some(self.remote.code.trim().to_string()).filter(|c| !c.is_empty());
        self.remote.connecting = true;
        self.remote.status = format!("Connecting to {addr}...");
        worker::connect(&self.rt, self.tx.clone(), addr, code, self.identity.clone(), self.device_name.clone(), self.limits.clone());
    }

    fn disconnect_remote(&mut self) {
        if let Some(s) = self.remote.session.take() { s.close(); }
        self.remote.shares.clear();
        self.remote.status = "Disconnected".into();
        if matches!(self.right.source, Some(Source::Remote { .. })) {
            self.right = PanelState::new();
            self.plan = None;
        }
    }

    fn stop_host(&mut self) {
        if let Some(e) = self.host.endpoint.take() { e.close(0u32.into(), b"host stopped"); }
        self.host.advertiser = None;
        self.host.running = false;
        self.host.active_code = None;
        self.host.status = "Stopped".into();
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
        ctx.limits = self.limits.clone();
        ctx.pairing = Arc::new(PairingManager::new(Default::default()));
        // Folders you shared before stay shared the next time you host.
        if let Some(s) = std::fs::read(shares_path()).ok().and_then(|d| serde_json::from_slice(&d).ok()) {
            ctx.shares = parking_lot::Mutex::new(s);
        }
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
            save_shares(&ctx);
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
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                Event::Scanned { side, snapshot, complete, note } => {
                    let p = self.panel(side);
                    p.scanning = false;
                    p.note = if complete { String::new() } else { note.clone() };
                    p.set(snapshot);
                    if !complete { self.log(format!("{}: {note}", self.side_name(side))); }
                }
                Event::ScanFailed(side, e) => {
                    let p = self.panel(side);
                    p.scanning = false;
                    p.note = e.clone();
                    self.log(format!("{}: {e}", self.side_name(side)));
                }
                Event::Planned(plan) => {
                    self.comparing = false;
                    let v = PlanView::new(plan);
                    self.exec = None;
                    self.last_summary = Some(if v.visible.is_empty() { "Both sides already match".into() } else { format!("{} changes found", v.visible.len()) });
                    self.show_preview = !v.visible.is_empty();
                    self.tray_state = if v.visible.is_empty() { "synced" } else { "idle" };
                    self.plan = Some(v);
                }
                Event::PlanFailed(e) => {
                    let e = name_sides(&e, &(self.side_name(Side::Left), self.side_name(Side::Right)));
                    self.comparing = false;
                    self.exec = None;
                    self.tray_state = "warning";
                    self.log(e.clone());
                    self.last_summary = Some(e);
                    self.show_log = true;
                }
                Event::Finished { report } => {
                    self.exec = None;
                    self.left.scanning = true;
                    self.right.scanning = true;
                    let n = report.errors.len();
                    let what = format!("{} copied, {} deleted, {}", report.copied, report.deleted, human_bytes(report.bytes));
                    let s = if report.cancelled { format!("Cancelled: {what}") } else if n > 0 { format!("Finished with {n} problem(s): {what}") } else { format!("Done: {what}") };
                    self.tray_state = if n > 0 || report.cancelled { "warning" } else { "synced" };
                    self.log(s.clone());
                    for e in report.errors.iter().take(400) { self.log(format!("  {} {}", e.rel, e.message)); }
                    self.show_log |= n > 0;
                    self.last_summary = Some(s);
                }
                Event::Connected(s, shares) => {
                    self.remote.connecting = false;
                    self.remote.code.clear();
                    self.remote.status = format!("Connected to {} · {} shared folder(s)", s.server_name, shares.len());
                    self.remote.session = Some(s);
                    self.remote.shares = shares;
                }
                Event::ConnectFailed(e) => {
                    self.remote.connecting = false;
                    self.remote.status = format!("Could not connect: {e}");
                }
                Event::Hosting(ep, addr) => {
                    let port = ep.local_addr().map(|a| a.port()).unwrap_or(9777);
                    self.host.advertiser = janus_remote::discovery::Advertiser::advertise(&self.device_name, &self.identity.device_id(), port).ok();
                    self.host.endpoint = Some(ep);
                    self.host.running = true;
                    find_addresses(self.tx.clone());
                    self.host.status = format!("Visible on this network as \u{201c}{}\u{201d} · {addr} (UDP)", self.device_name);
                }
                Event::HostFailed(e) => {
                    self.host.running = false;
                    self.host.status = format!("Could not start: {e}");
                }
                Event::Addresses(local, public) => self.ips = (local, public),
                Event::ChatBot(b) => {
                    self.chat_loading = false;
                    if let (Some(b), None) = (&b, &self.chat_link) { self.chat_link = Some(crate::net::chat_link(b)); }
                    self.chat_bot = b;
                }
                Event::Update(Ok(v)) => if !self.updating && !self.updated { self.update = v },
                Event::Update(Err(e)) => self.log(e),
                Event::Updated(r) => {
                    self.updating = false;
                    match r { Ok(()) => self.updated = true, Err(e) => { self.log(e); self.show_log = true; } }
                }
            }
        }
        if self.left.scanning || self.right.scanning || self.remote.connecting || self.updating || self.exec.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(80));
        }
    }
}

fn find_addresses(tx: Tx) {
    std::thread::spawn(move || tx.send(Event::Addresses(crate::net::local_ips(), crate::net::public_ip())));
}

fn limits_path() -> PathBuf {
    janus_remote::config_dir().join("limits.json")
}

fn load_limits() -> (f64, f64) {
    std::fs::read(limits_path()).ok().and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default()
}

fn set_limits(l: &Limits, (up, down): (f64, f64)) {
    l.up.set((up.max(0.0) * 1048576.0) as u64);
    l.down.set((down.max(0.0) * 1048576.0) as u64);
}

fn shares_path() -> PathBuf {
    janus_remote::config_dir().join("shares.json")
}

fn save_shares(ctx: &HostContext) {
    if let Ok(d) = serde_json::to_vec_pretty(&*ctx.shares.lock()) {
        let _ = std::fs::write(shares_path(), d);
    }
}

fn hostname() -> String {
    std::env::var("JANUS_NAME").or_else(|_| std::env::var("COMPUTERNAME")).ok()
        .or_else(|| std::process::Command::new("hostname").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().trim_end_matches(".local").to_string()))
        .filter(|s| !s.is_empty()).unwrap_or_else(|| "Janus device".into())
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
        if self.show_limits { self.limits_window(ctx); }
        if self.show_chat { self.chat_window(ctx); }
        if self.show_log {
            let mut open = true;
            egui::Window::new("  Activity and problems").open(&mut open).default_width(560.0).default_height(260.0).show(ctx, |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, false]).stick_to_bottom(true).show_rows(ui, 18.0, self.logs.len(), |ui, range| {
                    for l in &self.logs[range] { ui.label(RichText::new(display(l)).small()); }
                });
            });
            self.show_log = open;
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
                    ui.add(egui::Image::from_bytes("bytes://janus-logo.png", include_bytes!("../../../dist/png/janus-64.png")).fit_to_exact_size(egui::vec2(28.0, 28.0)));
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
                            self.plan = None;
                        }
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        // Primary actions
                        let can_run = self.plan.as_ref().is_some_and(|p| p.runnable > 0) && !self.busy();
                        if accent_button(ui, "Synchronize", theme::ORANGE, can_run).clicked() {
                            self.run_sync();
                        }
                        if accent_button(ui, "Compare", theme::LIGHT, !self.busy()).clicked() {
                            self.compare();
                        }
                        if ui.checkbox(&mut self.exact_content, RichText::new("Exact").small()).on_hover_text("Also compare file contents (BLAKE3). Slower, but certain.").changed() { self.plan = None; }
                        ui.add_space(8.0);
                        if ui.add(egui::Button::new("Chat").rounding(Rounding::same(8.0))).on_hover_text("Private Telegram chat with the other person").clicked() {
                            self.show_chat = !self.show_chat;
                            if self.show_chat && self.chat_bot.is_none() && !self.chat_loading {
                                self.chat_loading = true;
                                let tx = self.tx.clone();
                                std::thread::spawn(move || tx.send(Event::ChatBot(crate::net::chat_bot())));
                            }
                        }
                        let host_label = if self.host.running { "⇄ Hosting" } else { "⇄ Host" };
                        let host_col = if self.host.running { theme::ORANGE } else { theme::PANEL_ALT };
                        if ui.add(egui::Button::new(RichText::new(host_label).color(if self.host.running { theme::BG } else { theme::TEXT }))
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
        let fill = if selected { theme::SKY } else { theme::PANEL_ALT };
        let text = if selected { theme::BG } else { theme::TEXT_DIM };
        if ui.add(egui::Button::new(RichText::new(label).color(text)).fill(fill).rounding(Rounding::same(7.0))).clicked() {
            self.mode = mode;
            self.plan = None;
            self.show_preview = false;
        }
    }

    fn central(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(egui::Frame::default().fill(theme::BG).inner_margin(egui::Margin::same(12.0)))
            .show(ctx, |ui| {
                // Two equal columns; egui computes each column's width exactly,
                // which is robust to content width and DPI scaling.
                ui.columns(2, |columns| {
                    self.render_panel(&mut columns[0], Side::Left);
                    self.render_panel(&mut columns[1], Side::Right);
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
                // Header: whose files these are, and which way they will go
                ui.horizontal(|ui| {
                    ui.add(egui::Label::new(RichText::new(self.side_name(side).to_uppercase()).small().color(theme::SKY).strong()).truncate());
                    let (tag, hint) = match (self.mode, (self.direction == Direction::LeftToRight) == is_left) {
                        (SyncMode::TwoWay, _) => ("BOTH WAYS", "Changes are copied in both directions"),
                        (_, true) => ("FROM", "Files are copied from here"),
                        (_, false) => ("TO", "Files are copied to here"),
                    };
                    let tag_color = if tag == "TO" { theme::LIGHT } else { theme::MIST };
                    ui.scope(|ui| chip(ui, tag, tag_color)).response.on_hover_text(hint);
                });
                ui.horizontal(|ui| {
                    let (scanning, (count, bytes), note) = {
                        let p = if is_left { &self.left } else { &self.right };
                        (p.scanning, p.totals, p.note.clone())
                    };
                    if ui.add_enabled(!self.busy(), egui::Button::new("⊞ Open")).clicked() {
                        self.pick_folder(side);
                    }
                    if ui.add_enabled(!self.busy(), egui::Button::new("⟳")).on_hover_text("Rescan").clicked() {
                        self.rescan(side);
                    }
                    if !is_left {
                        if ui.button("◎ Remote").on_hover_text("Connect to a remote device").clicked() {
                            self.remote.open = !self.remote.open;
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if scanning {
                            ui.add(egui::Spinner::new().color(theme::SKY));
                            ui.label(RichText::new("scanning…").small().color(theme::TEXT_DIM));
                        } else {
                            ui.label(RichText::new(format!("{count} files · {}", human_bytes(bytes))).small().color(theme::TEXT_DIM));
                        }
                        if !note.is_empty() {
                            ui.label(RichText::new("⚠ incomplete").small().color(theme::LIGHT)).on_hover_text(note);
                        }
                    });
                });
                ui.label(RichText::new({
                    let p = if is_left { &self.left } else { &self.right };
                    display(&p.title()).into_owned()
                }).small().color(theme::TEXT_DIM));
                ui.add_space(4.0);

                // Filter box
                {
                    let p = if is_left { &mut self.left } else { &mut self.right };
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("⚲").small());
                        ui.add(egui::TextEdit::singleline(&mut p.filter).hint_text(RichText::new("filter…").color(theme::BLUE.gamma_multiply(1.5))).desired_width(f32::INFINITY)).changed().then(|| p.refilter());
                    });
                }
                ui.add_space(4.0);

                // Remote connection controls for the right panel
                if !is_left && (self.remote.open || self.right.source.is_none()) {
                    self.remote_controls(ui);
                    ui.separator();
                }

                // Virtualized file list
                self.render_file_table(ui, side);
            });
    }

    fn render_file_table(&mut self, ui: &mut egui::Ui, side: Side) {
        let is_left = side == Side::Left;
        let rows = if is_left { &self.left.rows } else { &self.right.rows };
        let kinds = self.plan.as_ref().map(|p| &p.kinds);

        let text_height = 22.0;
        ui.push_id(if is_left { "left_tbl" } else { "right_tbl" }, |ui| {
                TableBuilder::new(ui)
                    .auto_shrink([false, false])
                    .striped(true)
                    .cell_layout(Layout::left_to_right(Align::Center))
                    .column(Column::remainder().at_least(120.0).clip(true))
                    .column(Column::exact(84.0))
                    .header(20.0, |mut header| {
                        header.col(|ui| { ui.label(RichText::new("Name").small().color(theme::TEXT_DIM)); });
                        header.col(|ui| { ui.label(RichText::new("Size").small().color(theme::TEXT_DIM)); });
                    })
                    .body(|body| {
                        body.rows(text_height, rows.len(), |mut row| {
                            let i = row.index();
                            let Row { rel, size, is_dir } = &rows[i];
                            let kind = kinds.and_then(|m| m.get(rel).copied());
                            row.col(|ui| {
                                let icon = if *is_dir { "▸" } else { "▫" };
                                let color = kind.map(theme::action_color).unwrap_or(theme::TEXT);
                                ui.label(RichText::new(format!("{icon} {}", display(rel))).color(color));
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
        egui::Frame::default().fill(theme::PANEL_ALT).rounding(Rounding::same(10.0)).inner_margin(egui::Margin::same(12.0)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("REMOTE COMPUTER").small().strong().color(theme::MIST));
            if !self.remote.status.is_empty() {
                ui.label(RichText::new(&self.remote.status).small().color(theme::TEXT));
            }
            if let Some(session) = self.remote.session.clone() {
                for s in self.remote.shares.clone() {
                    let writable = s.access == Access::ReadWrite;
                    let text = format!("▸ {}   {}", display(&s.name), if writable { "read/write" } else { "read-only" });
                    if ui.add_enabled(!self.busy(), egui::Button::new(text).min_size(egui::vec2(ui.available_width(), 30.0))).clicked() {
                        self.remote.open = false;
                        self.set_source(Side::Right, Source::Remote { session: session.clone(), share: s.name, writable });
                    }
                }
                if self.remote.shares.is_empty() {
                    ui.label(RichText::new("That computer is not sharing any folder yet.").small().color(theme::TEXT_DIM));
                }
                if ui.add_enabled(!self.busy(), egui::Button::new("Disconnect")).clicked() { self.disconnect_remote(); }
                return;
            }
            let me = self.identity.device_id();
            let peers: Vec<_> = self.peers.lock().values().filter(|p| p.device_id != Some(me)).cloned().collect();
            ui.horizontal(|ui| {
                ui.label(RichText::new("Pairing code").small().color(theme::TEXT_DIM));
                ui.add(egui::TextEdit::singleline(&mut self.remote.code).desired_width(110.0).hint_text(RichText::new("first time only").color(theme::BLUE.gamma_multiply(1.5))));
            });
            let enabled = !self.remote.connecting && !self.busy();
            ui.label(RichText::new(if peers.is_empty() { "Looking for computers on this network..." } else { "On this network" }).small().color(theme::TEXT_DIM));
            for p in peers {
                let Some(ip) = p.addresses.iter().find(|a| a.is_ipv4()) else { continue };
                let addr = format!("{ip}:{}", p.port);
                ui.horizontal(|ui| {
                    if accent_button(ui, "Connect", theme::ORANGE, enabled).clicked() { self.connect_remote(addr.clone()); }
                    ui.label(RichText::new(&p.name).strong());
                    ui.label(RichText::new(&addr).small().color(theme::TEXT_DIM));
                });
            }
            ui.horizontal(|ui| {
                ui.label(RichText::new("Or by address").small().color(theme::TEXT_DIM));
                ui.add(egui::TextEdit::singleline(&mut self.remote.addr).desired_width(170.0).hint_text(RichText::new("203.0.113.5:9777").color(theme::BLUE.gamma_multiply(1.5))));
                if accent_button(ui, "Connect", theme::ORANGE, enabled && !self.remote.addr.trim().is_empty()).clicked() {
                    let a = self.remote.addr.trim();
                    let a = if a.contains(':') { a.to_string() } else { format!("{a}:9777") };
                    self.connect_remote(a);
                }
            });
        });
    }

    fn preview_window(&mut self, ctx: &egui::Context) {
        let Some(v) = self.plan.take() else { return };
        let mut v = v;
        let mut open = self.show_preview;
        let mut run = false;
        let mut resolve: Option<(usize, Direction)> = None;
        let names = (self.side_name(Side::Left), self.side_name(Side::Right));
        egui::Window::new(RichText::new("  Preview changes").strong()).open(&mut open).default_width(640.0).default_height(440.0).show(ctx, |ui| {
            let plan = &v.plan;
            let n = |k| plan.count(k);
            ui.horizontal(|ui| {
                chip(ui, &format!("{} new", n(ActionKind::CopyNew)), theme::SKY);
                chip(ui, &format!("{} overwrite", n(ActionKind::Overwrite)), theme::LIGHT);
                chip(ui, &format!("{} delete", n(ActionKind::Delete) + n(ActionKind::DeleteDir)), theme::CORAL);
                chip(ui, &format!("{} conflict", n(ActionKind::Conflict)), theme::CORAL);
                ui.label(RichText::new(format!("{} to transfer", human_bytes(plan.bytes_to_copy()))).color(theme::TEXT_DIM).small());
            });
            ui.separator();
            let h = (ui.available_height() - 50.0).max(120.0);
            egui::ScrollArea::vertical().auto_shrink([false, false]).max_height(h).show_rows(ui, 30.0, v.visible.len(), |ui, range| {
                for &i in &v.visible[range] {
                    let a = &plan.actions[i];
                    ui.horizontal(|ui| {
                        ui.set_height(30.0);
                        let (sym, col) = action_symbol(a.kind);
                        ui.label(RichText::new(sym).color(col).monospace());
                        if a.kind == ActionKind::Conflict {
                            if ui.small_button(format!("Keep {} →", names.0)).clicked() { resolve = Some((i, Direction::LeftToRight)); }
                            if ui.small_button(format!("← Keep {}", names.1)).clicked() { resolve = Some((i, Direction::RightToLeft)); }
                        } else {
                            ui.label(RichText::new(if a.direction == Direction::LeftToRight { "→" } else { "←" }).color(theme::TEXT_DIM));
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(RichText::new(name_sides(&a.detail, &names)).small().color(theme::TEXT_DIM));
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| { ui.add(egui::Label::new(display(&a.rel)).truncate()); });
                        });
                    });
                }
            });
            ui.separator();
            ui.horizontal(|ui| {
                run = accent_button(ui, "Synchronize now", theme::ORANGE, v.runnable > 0 && !self.busy()).clicked();
                if plan.has_conflicts() {
                    ui.label(RichText::new("⚠ Unresolved conflicts are left untouched").small().color(theme::LIGHT));
                }
            });
        });
        if let Some((i, d)) = resolve {
            let rel = v.plan.actions[i].rel.clone();
            if janus_core::compare::resolve_conflict(&mut v.plan, i, d, &self.left.snapshot, &self.right.snapshot) {
                v.kinds.insert(rel, v.plan.actions[i].kind);
                v.runnable += 1;
            } else {
                self.log(format!("{rel}: a file and a folder share this name; rename one of them"));
                self.show_log = true;
            }
        }
        self.plan = Some(v);
        self.show_preview = open;
        if run { self.run_sync(); }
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
                        .small().monospace().color(theme::SKY));
                });
                ui.separator();
                self.address_rows(ui);
                ui.separator();

                // Start / listen controls
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Bind").small());
                    ui.add_enabled(!self.host.running,
                        egui::TextEdit::singleline(&mut self.host.bind_addr).desired_width(150.0));
                    if !self.host.running {
                        if accent_button(ui, "Start hosting", theme::ORANGE, true).clicked() {
                            self.start_host();
                        }
                    } else {
                        ui.label(RichText::new("● live").small().color(theme::MIST).strong());
                        if ui.button("Stop").clicked() { self.stop_host(); }
                    }
                });
                if !self.host.status.is_empty() {
                    ui.label(RichText::new(&self.host.status).small().color(theme::TEXT_DIM));
                }

                if self.host.running {
                    ui.separator();
                    // Pairing code
                    ui.horizontal(|ui| {
                        if accent_button(ui, "Generate pairing code", theme::LIGHT, true).clicked() {
                            self.generate_code();
                        }
                        if let Some(code) = &self.host.active_code {
                            ui.label(RichText::new(code).heading().strong().color(theme::LIGHT));
                            if ui.button("❐").on_hover_text("Copy").clicked() {
                                ui.output_mut(|o| o.copied_text = code.replace('-', ""));
                            }
                        }
                    });
                    ui.label(RichText::new("Share this code with the other device. It is single-use and expires in ~2 minutes.")
                        .small().color(theme::TEXT_DIM));

                    ui.separator();
                    // Shared folders
                    ui.label(RichText::new("SHARED FOLDERS").small().strong().color(theme::MIST));
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut self.host.new_share_name)
                            .desired_width(130.0).hint_text(RichText::new("share name (optional)").color(theme::BLUE.gamma_multiply(1.5))));
                        ui.checkbox(&mut self.host.new_share_rw, RichText::new("writable").small());
                        if accent_button(ui, "⊞ Add folder", theme::BLUE, true).clicked() {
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
                                        Access::ReadWrite => ("rw", theme::LIGHT),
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
                                save_shares(&c);
                                self.log(format!("Stopped sharing '{name}'"));
                            }
                        }
                    }

                    ui.separator();
                    // Paired devices
                    ui.label(RichText::new("PAIRED DEVICES").small().strong().color(theme::MIST));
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

    /// The addresses to read out or paste to the other person.
    fn address_rows(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("YOUR IP ADDRESS").small().strong().color(theme::MIST));
        let port = self.host.bind_addr.rsplit(':').next().unwrap_or("9777").to_string();
        let mut rows: Vec<(std::net::Ipv4Addr, &str)> = self.ips.0.iter().map(|(a, vpn)| (*a, if *vpn { "VPN" } else { "same network" })).collect();
        if let Some(p) = self.ips.1 { rows.push((p, "internet")); }
        for (ip, kind) in rows {
            let addr = format!("{ip}:{port}");
            ui.horizontal(|ui| {
                ui.label(RichText::new(&addr).strong().color(theme::SKY));
                ui.label(RichText::new(kind).small().color(theme::TEXT_DIM));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Copy").clicked() { ui.output_mut(|o| o.copied_text = addr.clone()); }
                });
            });
        }
        if self.ips.1.is_some() {
            ui.label(RichText::new(format!("The internet address works only if your router forwards UDP port {port}.")).small().color(theme::TEXT_DIM));
        }
    }

    fn limits_window(&mut self, ctx: &egui::Context) {
        let mut open = true;
        egui::Window::new("  Speed limits").open(&mut open).resizable(false).default_width(330.0).show(ctx, |ui| {
            ui.label(RichText::new("For syncing with another computer. Changes apply at once, even during a sync.").small().color(theme::TEXT_DIM));
            ui.add_space(4.0);
            let mut changed = false;
            for (label, v) in [("Upload", &mut self.limit_mb.0), ("Download", &mut self.limit_mb.1)] {
                ui.horizontal(|ui| {
                    let mut on = *v > 0.0;
                    ui.allocate_ui_with_layout(egui::vec2(130.0, 26.0), Layout::left_to_right(Align::Center), |ui| {
                        ui.set_min_width(130.0);
                        if ui.checkbox(&mut on, format!("Limit {}", label.to_lowercase())).changed() { *v = if on { 5.0 } else { 0.0 }; changed = true; }
                    });
                    if on {
                        changed |= ui.add(egui::DragValue::new(v).range(0.1..=10_000.0).speed(0.1).max_decimals(1).suffix(" MB/s")).changed();
                    } else {
                        ui.label(RichText::new("No limit").small().color(theme::TEXT_DIM));
                    }
                });
            }
            if changed {
                set_limits(&self.limits, self.limit_mb);
                if let Ok(d) = serde_json::to_vec(&self.limit_mb) { let _ = std::fs::write(limits_path(), d); }
            }
        });
        self.show_limits = open;
    }

    fn chat_window(&mut self, ctx: &egui::Context) {
        let mut open = true;
        egui::Window::new("  Telegram chat").open(&mut open).resizable(false).default_width(430.0).show(ctx, |ui| {
            if self.chat_loading {
                ui.horizontal(|ui| { ui.spinner(); ui.label("Preparing your link..."); });
                return;
            }
            let (Some(bot), Some(link)) = (self.chat_bot.clone(), self.chat_link.clone()) else {
                ui.label("The chat service cannot be reached right now. Close this window and try again later.");
                return;
            };
            ui.label("Send this link to the other person. You both open it and press Start. That is all: whatever one writes, the other receives.");
            ui.add_space(4.0);
            ui.add(egui::Label::new(RichText::new(&link).small().color(theme::SKY)).wrap());
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if accent_button(ui, "Open in Telegram", theme::ORANGE, true).clicked() { ui.ctx().open_url(egui::OpenUrl::new_tab(&link)); }
                if accent_button(ui, "Copy link", theme::LIGHT, true).clicked() { ui.output_mut(|o| o.copied_text = link.clone()); }
                if ui.button("New link").clicked() { self.chat_link = Some(crate::net::chat_link(&bot)); }
            });
            ui.label(RichText::new("The link admits two people, so keep it private. Messages pass through the Janus bot; do not send passwords.").small().color(theme::TEXT_DIM));
        });
        self.show_chat = open;
    }

    fn limits_button(&mut self, ui: &mut egui::Ui) {
        let f = |v: f64| if v > 0.0 { format!("{v:.1}") } else { "-".into() };
        let (up, down) = self.limit_mb;
        let label = if up > 0.0 || down > 0.0 { format!("Limit: up {} / down {} MB/s", f(up), f(down)) } else { "Speed limits".into() };
        if ui.button(label).clicked() { self.show_limits = !self.show_limits; }
    }

    fn status_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("status")
            .frame(egui::Frame::default().fill(theme::PANEL).inner_margin(egui::Margin::symmetric(14.0, 8.0)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    // tray-state dot
                    let (dot, label) = match self.tray_state {
                        "syncing" => (theme::SKY, "Syncing"),
                        "synced" => (theme::SKY, "Up to date"),
                        "warning" => (theme::LIGHT, "Attention"),
                        _ => (theme::TEXT_DIM, "Idle"),
                    };
                    ui.label(RichText::new("●").color(dot));
                    ui.label(RichText::new(label).small().color(theme::TEXT_DIM));
                    ui.separator();

                    if let Some(exec) = &self.exec {
                        let mut toggle = false;
                        let p = &exec.progress;
                        let frac = p.fraction();
                        ui.add(egui::ProgressBar::new(frac)
                            .desired_width(180.0)
                            .fill(theme::ORANGE)
                            .text(RichText::new(format!("{:.0}%", frac * 100.0)).small()));
                        ui.label(RichText::new(format!("{} / {}",
                            p.done_files.load(std::sync::atomic::Ordering::Relaxed),
                            p.total_files.load(std::sync::atomic::Ordering::Relaxed))).small().color(theme::TEXT_DIM));
                        ui.label(RichText::new(human_bytes(p.done_bytes.load(std::sync::atomic::Ordering::Relaxed))).small().color(theme::SKY));
                        ui.separator();
                        ui.label(RichText::new(format!("⚡ {}", human_throughput(p.throughput_bps()))).small().color(theme::SKY));
                        let eta = p.eta_secs().map(human_duration).unwrap_or_else(|| "—".into());
                        ui.label(RichText::new(format!("ETA {eta}")).small().color(theme::TEXT_DIM));
                        let cur = p.current();
                        if p.errors.load(std::sync::atomic::Ordering::Relaxed) > 0 { ui.label(RichText::new(format!("⚠ {}", p.errors.load(std::sync::atomic::Ordering::Relaxed))).small().color(theme::LIGHT)); }
                        if let Some(c) = cur.first() {
                            ui.label(RichText::new(display(c)).small().color(theme::TEXT_DIM).italics());
                        }

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if exec.running {
                                if ui.button("✖ Cancel").clicked() { exec.control.cancel(); }
                                if exec.control.is_paused() {
                                    if ui.button("▶ Resume").clicked() { exec.control.resume(); }
                                } else if ui.button("‖ Pause").clicked() {
                                    exec.control.pause();
                                }
                                toggle = ui.button("Speed limits").clicked();
                            }
                        });
                        if toggle { self.show_limits = !self.show_limits; }
                    } else {
                        ui.label(RichText::new(self.last_summary.as_deref().unwrap_or("Ready")).small());
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(RichText::new(concat!("v", env!("CARGO_PKG_VERSION"))).small().color(theme::TEXT_DIM));
                            if let Some((ip, _)) = self.ips.0.first().copied() {
                                if ui.button(RichText::new(format!("My IP {ip}")).small()).on_hover_text("Click to copy").clicked() { ui.output_mut(|o| o.copied_text = ip.to_string()); }
                            }
                            self.limits_button(ui);
                            if ui.button("Activity").clicked() { self.show_log = !self.show_log; }
                            if self.updated {
                                if accent_button(ui, "Restart to finish update", theme::ORANGE, true).clicked() { crate::update::restart(&self.exe); }
                            } else if let Some(v) = self.update.clone() {
                                let label = if self.updating { "Updating...".to_string() } else { format!("Update to {v}") };
                                if accent_button(ui, &label, theme::BLUE, !self.updating).clicked() {
                                    self.updating = true;
                                    let tx = self.tx.clone();
                                    std::thread::spawn(move || tx.send(Event::Updated(crate::update::install(&v))));
                                }
                            }
                        });
                    }
                });
            });
    }
}

/// The engine says "the left" and "the right"; people see the panel names.
fn name_sides(text: &str, names: &(String, String)) -> String {
    text.replace("the left", &names.0).replace("the right", &names.1)
}

fn action_symbol(kind: ActionKind) -> (&'static str, Color32) {
    match kind {
        ActionKind::CopyNew => ("[+]", theme::SKY),
        ActionKind::Overwrite => ("[~]", theme::LIGHT),
        ActionKind::Delete | ActionKind::DeleteDir => ("[-]", theme::CORAL),
        ActionKind::CreateDir => ("[d]", theme::TEXT_DIM),
        ActionKind::Conflict => ("[!]", theme::CORAL),
        ActionKind::Skip => ("[=]", theme::TEXT_DIM),
    }
}

fn accent_button(ui: &mut egui::Ui, label: &str, color: Color32, enabled: bool) -> egui::Response {
    ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(label).color(if color != theme::BLUE { theme::BG } else { Color32::WHITE }).strong())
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
