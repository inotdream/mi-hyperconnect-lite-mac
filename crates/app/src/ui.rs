//! Pixel-faithful Light-Mode 3-step wizard + Feature Hub matching Mi HyperConnect Lite v1.4.2.
//! Every row uses explicit computed widths (zero nested right-to-left clipping/overlap bugs).
use crate::{
    daemon::{DaemonCommand, DaemonEvent, DaemonHandle, TransferSnapshot},
    diagnostics::{self, DiagnosticReport, Severity},
    tray::{AppTray, TrayAction},
    win32_window,
};
use egui::{
    Align, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Frame,
    Layout, Margin, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions,
    Vec2, ViewportCommand,
};
use mi_core::{
    AccountRecord, AppConfig, UpdateSource,
    config::TrayOpenMode,
    discovery::DeviceEndpoint,
    paths,
    updater::{self, CheckOutcome, DownloadProgress, DownloadResult, ReleaseInfo},
};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};

// Apple HIG / macOS System Settings Inset-Grouped Light palette
const WIN_BG: Color32 = Color32::from_rgb(245, 245, 247);
const OUTER_BORDER: Color32 = Color32::from_rgb(210, 210, 215);
const CARD_BG: Color32 = Color32::WHITE;
const CARD_BORDER: Color32 = Color32::from_rgb(229, 229, 234);
const STEP_TRACK_BG: Color32 = Color32::from_rgb(232, 232, 237);
const TEXT_PRIMARY: Color32 = Color32::from_rgb(29, 29, 31);
const TEXT_SECONDARY: Color32 = Color32::from_rgb(110, 110, 115);
const TEXT_MUTED: Color32 = Color32::from_rgb(134, 134, 139);
const BLUE: Color32 = Color32::from_rgb(0, 122, 255);
const BLUE_HOVER: Color32 = Color32::from_rgb(0, 98, 204);
const BLUE_LINK: Color32 = Color32::from_rgb(0, 102, 204);
const GREEN: Color32 = Color32::from_rgb(52, 199, 89);
const GREEN_TEXT: Color32 = Color32::from_rgb(26, 127, 55);
const GREEN_BG: Color32 = Color32::from_rgb(234, 248, 238);
const GREEN_BORDER: Color32 = Color32::from_rgb(194, 235, 201);
const AMBER: Color32 = Color32::from_rgb(178, 80, 0);
const RED: Color32 = Color32::from_rgb(255, 59, 48);
const BTN_SOFT_BG: Color32 = Color32::from_rgb(242, 242, 247);
const BTN_SOFT_HOVER: Color32 = Color32::from_rgb(229, 229, 234);
const TOGGLE_OFF: Color32 = Color32::from_rgb(229, 229, 234);
const DIVIDER: Color32 = Color32::from_rgb(235, 235, 240);

pub const WIN_W: f32 = 480.0;
pub const SEND_WIN_W: f32 = 312.0;
pub const SEND_POCKET_H: f32 = 352.0;
pub const WIN_H_LOGIN: f32 = 536.0;
pub const WIN_H_SETTINGS: f32 = 620.0;
pub const WIN_H_LAUNCH: f32 = 564.0;
pub const WIN_H_SEND: f32 = 496.0;
pub const WIN_H_SEND_CONTEXT: f32 = 392.0;
const MAX_AVATAR_BYTES: u64 = 20 * 1024 * 1024;
const DIAG_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
const SEND_AWAITING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
const UPDATE_UP_TO_DATE_DURATION: std::time::Duration = std::time::Duration::from_secs(3);
const UPDATE_ERROR_BANNER_DURATION: std::time::Duration = std::time::Duration::from_secs(4);
const MAX_SEND_ITEMS_INLINE: usize = 1;
pub const UPDATE_WIN_W: f32 = 460.0;
pub const UPDATE_WIN_H: f32 = 476.0;
const MAX_UPDATE_PAYLOAD_BYTES: u64 = 256 * 1024;

enum UpdateDownloadMsg {
    Progress(DownloadProgress),
    Done(Result<DownloadResult, String>),
}

pub fn demo_release_info() -> ReleaseInfo {
    ReleaseInfo {
        tag: "v2.5.0".into(),
        version: "2.5.0".into(),
        name: "v2.5.0 示例更新".into(),
        body: "## 更新亮点\n- 新增自动检查更新与国内镜像加速下载\n- 优化局域网与手机个人热点文件传输稳定性\n- 支持用户按需开启高速传输（Wi-Fi 直连）\n\n## 修复内容\n- 修复部分机型在热点场景下发送文件提示连接失败的问题\n- 增强网络接口瞬间波动时的会话容错能力".into(),
        published_at: "2026-12-23".into(),
        html_url: updater::GITHUB_RELEASES_PAGE.into(),
        asset: Some(updater::ReleaseAsset {
            name: updater::expected_asset_name().into(),
            url: format!(
                "{}v2.5.0/{}",
                updater::ALLOWED_DOWNLOAD_PREFIX,
                updater::expected_asset_name()
            ),
            size: 5_600_000,
        }),
        checksums_url: None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SendUiMode {
    /// Launched from Windows right-click / SendTo with preselected files (compact view).
    ContextMenu,
    /// Launched from Settings / Tray or transitioned after a right-click send completes.
    InApp,
    /// Auto-popped on macOS Finder file drag; auto-dismisses when drag is cancelled or finishes.
    DropPocket,
}

impl SendUiMode {
    pub fn window_height(self) -> f32 {
        match self {
            SendUiMode::ContextMenu => WIN_H_SEND_CONTEXT,
            SendUiMode::InApp => WIN_H_SEND,
            SendUiMode::DropPocket => SEND_POCKET_H,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Login,
    Settings,
    Launch,
    SendFiles,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HubTab {
    Devices,
    Transfer,
    General,
}

impl Screen {
    pub fn window_height(self) -> f32 {
        match self {
            Screen::Login => WIN_H_LOGIN,
            Screen::Settings => WIN_H_SETTINGS,
            Screen::Launch => WIN_H_LAUNCH,
            Screen::SendFiles => WIN_H_SEND,
        }
    }
}

/// Cap a desired window height (egui logical points) to the primary work
/// area so the window never overflows the screen at high DPI scaling
/// (e.g. 1080p @ 150%). Non-Windows / unknown work area: desired unchanged.
pub fn clamped_window_height(desired: f32) -> f32 {
    let max_h = win32_window::primary_work_area_logical_size()
        .map(|[_, h]| (h - 24.0).max(460.0))
        .unwrap_or(desired);
    desired.min(max_h)
}

pub struct MiApp {
    screen: Screen,
    config: AppConfig,
    account: Option<AccountRecord>,
    avatar_tex: Option<TextureHandle>,
    avatar_loaded_path: Option<PathBuf>,
    qr_tex: Option<TextureHandle>,
    show_qr_panel: bool,
    qr_status: String,
    session_status: String,
    devices: Vec<DeviceEndpoint>,
    connected_peers: Vec<(std::net::Ipv4Addr, u16)>,
    #[cfg(target_os = "macos")]
    mirror_error: Option<std::time::Instant>,
    send_queue: Vec<PathBuf>,
    send_mode: SendUiMode,
    pocket_opened_at: std::time::Instant,
    pocket_release_seen_at: Option<std::time::Instant>,
    send_awaiting_result: bool,
    send_awaiting_since: Option<std::time::Instant>,
    send_result_overlay: Option<(bool, String, std::time::Instant)>,
    transfer: Option<TransferSnapshot>,
    logs: VecDeque<String>,
    daemon: Option<DaemonHandle>,
    preview_mode: bool,
    feature_hub_mode: bool,
    hub_tab: HubTab,
    tray: Option<AppTray>,
    tray_state_mode: TrayOpenMode,
    allow_quit: bool,
    last_window_h: f32,
    last_outer_pos: Option<[f32; 2]>,
    pos_dirty_at: Option<std::time::Instant>,
    show_devices_modal: bool,
    show_logs_modal: bool,
    show_diagnostics_modal: bool,
    diag_report: Option<DiagnosticReport>,
    diag_rx: Option<std::sync::mpsc::Receiver<DiagnosticReport>>,
    diag_deadline: Option<std::time::Instant>,
    diag_timed_out: bool,
    diag_copied: bool,
    path_text: String,
    device_name_text: String,
    dir_presets: Vec<(&'static str, PathBuf)>,
    dir_exists: bool,
    dir_check_rx: Option<std::sync::mpsc::Receiver<(u64, bool)>>,
    dir_check_gen: u64,
    dir_check_due_at: Option<std::time::Instant>,
    dir_check_started_at: Option<std::time::Instant>,
    rounded_applied: bool,
    window_visible: Arc<AtomicBool>,
    update_checking: bool,
    update_check_manual: bool,
    update_check_rx: Option<std::sync::mpsc::Receiver<Result<CheckOutcome, String>>>,
    update_status_banner: Option<(String, Color32, std::time::Instant)>,
    update_available: Option<ReleaseInfo>,
}

impl MiApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        config: AppConfig,
        initial_screen: Screen,
        preview_step: Option<u8>,
        initial_send_files: Vec<PathBuf>,
        send_mode: SendUiMode,
    ) -> Self {
        install_light_theme_and_fonts(&cc.egui_ctx);
        let preview_mode = preview_step.is_some();
        let feature_hub_mode = config.setup_completed && preview_step.is_none();
        let path_text = config.receive_dir.display().to_string();
        let device_name_text = config.device_name.clone();

        let (account, qr_status, session_status, devices) = if preview_mode {
            let demo_acc = AccountRecord {
                id: "demo-pc".into(),
                user_id: "1234567890".into(),
                profile: mi_core::DeviceProfile::Pc,
                region: mi_core::ServiceRegion::Cn,
                label: "小米用户".into(),
                avatar_path: None,
            };
            let demo_dev = vec![
                DeviceEndpoint {
                    local_ip: std::net::Ipv4Addr::new(192, 168, 1, 10),
                    ip: std::net::Ipv4Addr::new(192, 168, 1, 24),
                    port: 51888,
                    name: "Xiaomi 17 Pro".into(),
                    device_type: 1,
                    instance: "demo1".into(),
                },
                DeviceEndpoint {
                    local_ip: std::net::Ipv4Addr::new(192, 168, 1, 10),
                    ip: std::net::Ipv4Addr::new(192, 168, 1, 25),
                    port: 51888,
                    name: "Xiaomi Pad".into(),
                    device_type: 2,
                    instance: if cfg!(target_os = "macos") {
                        "ble-live-demo2"
                    } else {
                        "demo2"
                    }
                    .into(),
                },
            ];
            (
                Some(demo_acc),
                "扫码登录已就绪".into(),
                "已就绪 · 在线 2 台设备".into(),
                demo_dev,
            )
        } else {
            (
                None,
                "点击下方按钮生成二维码，使用小米手机/平板扫码登录".into(),
                "等待启动".into(),
                Vec::new(),
            )
        };

        let window_visible = Arc::new(AtomicBool::new(true));
        let (daemon, tray) = if preview_mode {
            (None, None)
        } else {
            match crate::ipc::ensure_daemon_and_connect(
                cc.egui_ctx.clone(),
                initial_screen == Screen::SendFiles,
            ) {
                Ok(h) => {
                    if config.setup_completed {
                        let _ = h.tx.try_send(DaemonCommand::StartService);
                    }
                    // Remote daemon owns the system tray icon (avoids duplicate icons!).
                    (Some(h), None)
                }
                Err(e) => {
                    tracing::warn!("IPC unavailable, falling back to in-process daemon: {e:#}");
                    let popup_tx = crate::popup_win32::spawn_popup_thread();
                    let confirm_fn = crate::popup_win32::make_confirm_offer_fn(popup_tx);
                    // Non-primary fallback: skip destructive P2P/partial startup cleanup.
                    let h = crate::daemon::spawn_daemon_with_sink(
                        config.clone(),
                        false,
                        |_| {},
                        Some((cc.egui_ctx.clone(), window_visible.clone())),
                        Some(confirm_fn),
                    );
                    if config.setup_completed {
                        let _ = h.tx.try_send(DaemonCommand::StartService);
                    }
                    let tr = if config.show_tray_icon {
                        let ctx_wake = cc.egui_ctx.clone();
                        AppTray::new(
                            Arc::new(move || ctx_wake.request_repaint()),
                            config.tray_open_mode,
                        )
                        .ok()
                    } else {
                        None
                    };
                    (Some(h), tr)
                }
            }
        };
        let dir_presets = build_dir_presets();
        let (dir_exists, dir_check_rx, dir_check_gen, dir_check_started_at) = if preview_mode {
            (true, None, 0, None)
        } else {
            let (tx, rx) = std::sync::mpsc::channel();
            let path = config.receive_dir.clone();
            let ctx_wake = cc.egui_ctx.clone();
            let started = std::thread::Builder::new()
                .name("mi-dir-check".into())
                .spawn(move || {
                    let exists = path.exists();
                    let _ = tx.send((1u64, exists));
                    ctx_wake.request_repaint();
                })
                .ok();
            if started.is_some() {
                (false, Some(rx), 1, Some(std::time::Instant::now()))
            } else {
                (false, None, 1, None)
            }
        };

        let connected_peers = if preview_mode {
            vec![
                (std::net::Ipv4Addr::new(192, 168, 1, 24), 51888),
                (std::net::Ipv4Addr::new(192, 168, 1, 25), 51888),
            ]
        } else {
            Vec::new()
        };

        let tray_state_mode = config.tray_open_mode;
        let initial_h = clamped_window_height(match initial_screen {
            Screen::SendFiles => send_mode.window_height(),
            other => other.window_height(),
        });
        let mut app = Self {
            screen: initial_screen,
            config,
            account,
            avatar_tex: None,
            avatar_loaded_path: None,
            qr_tex: None,
            show_qr_panel: false,
            qr_status,
            session_status,
            devices,
            connected_peers,
            #[cfg(target_os = "macos")]
            mirror_error: None,
            send_queue: initial_send_files,
            send_mode,
            pocket_opened_at: std::time::Instant::now(),
            pocket_release_seen_at: None,
            send_awaiting_result: false,
            send_awaiting_since: None,
            send_result_overlay: None,
            transfer: None,
            logs: VecDeque::from([format!(
                "小米互联轻量版 v{}（纯 Rust 原生协议）已启动",
                env!("CARGO_PKG_VERSION")
            )]),
            daemon,
            preview_mode,
            feature_hub_mode: if preview_step == Some(4) || preview_step == Some(7) {
                true
            } else {
                feature_hub_mode
            },
            hub_tab: HubTab::Devices,
            tray,
            tray_state_mode,
            allow_quit: false,
            last_window_h: initial_h,
            last_outer_pos: None,
            pos_dirty_at: None,
            show_devices_modal: false,
            show_logs_modal: false,
            show_diagnostics_modal: preview_step == Some(4),
            diag_report: (preview_step == Some(4)).then(diagnostics::demo_report),
            diag_rx: None,
            diag_deadline: None,
            diag_timed_out: false,
            diag_copied: false,
            path_text,
            device_name_text,
            dir_presets,
            dir_exists,
            dir_check_rx,
            dir_check_gen,
            dir_check_due_at: None,
            dir_check_started_at,
            rounded_applied: false,
            window_visible,
            update_checking: false,
            update_check_manual: false,
            update_check_rx: None,
            update_status_banner: None,
            update_available: None,
        };
        if !preview_mode && initial_screen != Screen::SendFiles {
            app.start_update_check(&cc.egui_ctx, false);
        }
        app
    }

    fn navigate(&mut self, ctx: &egui::Context, next: Screen, hub_mode: bool) {
        self.screen = next;
        self.feature_hub_mode = hub_mode;
        self.show_devices_modal = false;
        self.show_logs_modal = false;
        self.show_diagnostics_modal = false;
        let h = clamped_window_height(match next {
            Screen::SendFiles => self.send_mode.window_height(),
            other => other.window_height(),
        });
        if (self.last_window_h - h).abs() > 1.0 {
            self.last_window_h = h;
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(WIN_W, h)));
        }
    }

    fn sync_window_height(&mut self, ctx: &egui::Context, h: f32) {
        let h = clamped_window_height(h);
        if (self.last_window_h - h).abs() > 1.0 {
            self.last_window_h = h;
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(WIN_W, h)));
        }
    }

    fn record_window_pos(&mut self, ctx: &egui::Context) {
        if self.preview_mode {
            return;
        }
        if let Some(rect) = ctx.input(|i| i.viewport().outer_rect) {
            let p = [rect.min.x, rect.min.y];
            if !p[0].is_finite() || !p[1].is_finite() {
                return;
            }
            let moved = self
                .last_outer_pos
                .is_none_or(|prev| (prev[0] - p[0]).abs() > 1.5 || (prev[1] - p[1]).abs() > 1.5);
            if moved {
                self.last_outer_pos = Some(p);
                if self.screen == Screen::SendFiles {
                    self.config.send_window_pos = Some(p);
                } else {
                    self.config.settings_window_pos = Some(p);
                }
                self.pos_dirty_at = Some(std::time::Instant::now());
            }
        }
    }

    fn persist_window_pos_sync(&mut self, ctx: &egui::Context) {
        if self.preview_mode {
            return;
        }
        self.record_window_pos(ctx);
        if self.pos_dirty_at.take().is_some()
            && let Some(pos) = self.last_outer_pos
        {
            let is_send = self.screen == Screen::SendFiles;
            if let Some(d) = &self.daemon {
                let _ =
                    d.tx.try_send(DaemonCommand::UpdateWindowPos { is_send, pos });
            } else {
                let _ = AppConfig::save_window_pos(is_send, pos);
            }
        }
    }

    fn start_diagnostics(&mut self, ctx: &egui::Context) {
        if self.diag_rx.is_some() {
            return;
        }
        self.diag_report = None;
        self.diag_copied = false;
        self.diag_timed_out = false;
        let cfg = self.config.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx_wake = ctx.clone();
        match std::thread::Builder::new()
            .name("mi-diagnostics".into())
            .spawn(move || {
                let report = diagnostics::run_diagnostics(&cfg);
                let _ = tx.send(report);
                ctx_wake.request_repaint();
            }) {
            Ok(_) => {
                self.diag_rx = Some(rx);
                self.diag_deadline = Some(std::time::Instant::now() + DIAG_TIMEOUT);
            }
            Err(err) => {
                self.diag_deadline = None;
                tracing::warn!("failed to spawn diagnostics thread: {err}");
            }
        }
    }

    fn poll_diagnostics(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.diag_rx.as_ref() else {
            return;
        };
        match rx.try_recv() {
            Ok(report) => {
                self.diag_report = Some(report);
                self.diag_rx = None;
                self.diag_deadline = None;
                self.diag_timed_out = false;
                ctx.request_repaint();
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                if self
                    .diag_deadline
                    .is_some_and(|d| std::time::Instant::now() >= d)
                {
                    tracing::warn!("diagnostics timed out after {}s", DIAG_TIMEOUT.as_secs());
                    self.diag_rx = None;
                    self.diag_deadline = None;
                    self.diag_timed_out = true;
                    ctx.request_repaint();
                } else {
                    ctx.request_repaint_after(std::time::Duration::from_millis(120));
                }
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.diag_rx = None;
                self.diag_deadline = None;
            }
        }
    }

    fn spawn_dir_exists_check(&mut self, ctx: &egui::Context, path: PathBuf) {
        if self.preview_mode {
            return;
        }
        self.dir_check_gen = self.dir_check_gen.wrapping_add(1);
        let check_gen = self.dir_check_gen;
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx_wake = ctx.clone();
        if std::thread::Builder::new()
            .name("mi-dir-check".into())
            .spawn(move || {
                let exists = path.exists();
                let _ = tx.send((check_gen, exists));
                ctx_wake.request_repaint();
            })
            .is_ok()
        {
            self.dir_check_rx = Some(rx);
            self.dir_check_started_at = Some(std::time::Instant::now());
        }
    }

    fn schedule_dir_exists_check(&mut self, ctx: &egui::Context, delay_ms: u64) {
        if self.preview_mode {
            return;
        }
        if delay_ms == 0 {
            self.dir_check_due_at = None;
            let path = self.config.receive_dir.clone();
            self.spawn_dir_exists_check(ctx, path);
        } else {
            self.dir_check_due_at =
                Some(std::time::Instant::now() + std::time::Duration::from_millis(delay_ms));
            ctx.request_repaint_after(std::time::Duration::from_millis(delay_ms));
        }
    }

    fn poll_dir_exists_check(&mut self, ctx: &egui::Context) {
        if let Some(due) = self.dir_check_due_at {
            if std::time::Instant::now() >= due {
                self.dir_check_due_at = None;
                let path = self.config.receive_dir.clone();
                self.spawn_dir_exists_check(ctx, path);
            } else {
                let wait = due.saturating_duration_since(std::time::Instant::now());
                ctx.request_repaint_after(wait);
            }
        }
        let Some(rx) = self.dir_check_rx.as_ref() else {
            return;
        };
        match rx.try_recv() {
            Ok((check_gen, exists)) => {
                if check_gen == self.dir_check_gen {
                    self.dir_exists = exists;
                    self.dir_check_rx = None;
                    self.dir_check_started_at = None;
                    ctx.request_repaint();
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                if self
                    .dir_check_started_at
                    .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(10))
                {
                    ctx.request_repaint_after(std::time::Duration::from_millis(120));
                }
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.dir_check_rx = None;
                self.dir_check_started_at = None;
            }
        }
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        let Some(daemon) = &self.daemon else {
            return;
        };
        let mut pending_avatar: Option<PathBuf> = None;
        let mut daemon_disconnected = false;
        loop {
            let ev = match daemon.rx.try_recv() {
                Ok(ev) => ev,
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    daemon_disconnected = true;
                    break;
                }
            };
            match ev {
                DaemonEvent::AccountUpdated(rec) => {
                    pending_avatar = rec.as_ref().and_then(|r| r.avatar_path.clone());
                    handle_account_updated_send_state(
                        &mut self.send_awaiting_result,
                        &mut self.send_awaiting_since,
                    );
                    if rec.is_some() {
                        self.show_qr_panel = false;
                        // Release QR texture immediately after login (fixes AUDIT 1.3).
                        self.qr_tex = None;
                    }
                    self.account = rec;
                }
                DaemonEvent::QrReady { png_bytes } => {
                    if let Ok(img) = mi_core::common::decode_image_limited(&png_bytes) {
                        let rgba = img.to_rgba8();
                        let size = [rgba.width() as usize, rgba.height() as usize];
                        let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
                        self.qr_tex =
                            Some(ctx.load_texture("xiaomi-qr", color, TextureOptions::LINEAR));
                    }
                }
                DaemonEvent::QrStatus(s) => self.qr_status = s,
                DaemonEvent::DevicesUpdated(list) => self.devices = list,
                DaemonEvent::ConnectedPeersUpdated(keys) => self.connected_peers = keys,
                DaemonEvent::AppendSendFiles(paths) => {
                    if self.screen == Screen::SendFiles {
                        for p in paths {
                            if !self.send_queue.contains(&p) {
                                self.send_queue.push(p);
                            }
                        }
                    }
                }
                DaemonEvent::SessionState(s) => self.session_status = s,
                DaemonEvent::TransferUpdated(t) => {
                    if let Some(ref tr) = t {
                        let now = std::time::Instant::now();
                        if self.send_awaiting_result && !tr.done && tr.direction.starts_with("发送")
                        {
                            self.send_awaiting_since = Some(now);
                        }
                        if handle_terminal_send_transfer(
                            tr,
                            self.screen == Screen::SendFiles,
                            &mut self.send_awaiting_result,
                            &mut self.send_awaiting_since,
                            &mut self.send_queue,
                            &mut self.send_result_overlay,
                            now,
                        ) {
                            ctx.request_repaint_after(std::time::Duration::from_millis(80));
                        }
                    }
                    self.transfer = t;
                }
                DaemonEvent::ClipboardToast { .. } => {}
                DaemonEvent::Log(line) => {
                    self.logs.push_back(line);
                    while self.logs.len() > 120 {
                        self.logs.pop_front();
                    }
                }
            }
        }
        if daemon_disconnected
            && handle_send_channel_disconnected(
                &mut self.send_awaiting_result,
                &mut self.send_awaiting_since,
                &mut self.send_result_overlay,
                std::time::Instant::now(),
            )
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(80));
        }
        if let Some(path) = pending_avatar
            && self.avatar_loaded_path.as_ref() != Some(&path)
            && let Ok(bytes) = read_file_capped(&path, MAX_AVATAR_BYTES)
            && let Ok(img) = mi_core::common::decode_image_limited(&bytes)
        {
            let masked = make_circular_rgba(&img, 152);
            let color = egui::ColorImage::from_rgba_unmultiplied([152, 152], &masked);
            self.avatar_tex =
                Some(ctx.load_texture("xiaomi-avatar", color, TextureOptions::LINEAR));
            self.avatar_loaded_path = Some(path);
        }
    }

    fn save_config(&mut self, ctx: &egui::Context) {
        self.schedule_dir_exists_check(ctx, 0);
        if let Some(d) = &self.daemon {
            let _ =
                d.tx.try_send(DaemonCommand::UpdateConfig(self.config.clone()));
        } else if !self.preview_mode {
            let cfg = self.config.clone();
            std::thread::spawn(move || {
                let _ = cfg.save();
            });
        }
        let is_remote = self.daemon.as_ref().is_some_and(|d| d.is_remote_ipc);
        if !is_remote {
            if self.tray.is_none() && self.config.show_tray_icon && !self.preview_mode {
                self.tray_state_mode = self.config.tray_open_mode;
                let ctx_wake = ctx.clone();
                self.tray = AppTray::new(
                    Arc::new(move || ctx_wake.request_repaint()),
                    self.config.tray_open_mode,
                )
                .ok();
            } else if let Some(tray) = &mut self.tray {
                if self.tray_state_mode != self.config.tray_open_mode {
                    self.tray_state_mode = self.config.tray_open_mode;
                    tray.set_mode(self.config.tray_open_mode);
                }
                tray.set_visible(self.config.show_tray_icon);
            }
        }
    }

    fn close_or_hide(&mut self, ctx: &egui::Context) {
        self.persist_window_pos_sync(ctx);
        let is_remote = self.daemon.as_ref().is_some_and(|d| d.is_remote_ipc);
        if is_remote {
            // Exit GUI child process cleanly so OpenGL/CJK font/textures return to 0 MB!
            self.allow_quit = true;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        } else if self.config.setup_completed
            && self.config.show_tray_icon
            && self.tray.is_some()
            && !self.allow_quit
        {
            self.window_visible
                .store(false, std::sync::atomic::Ordering::Release);
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        } else {
            self.allow_quit = true;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }

    fn render_header(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        frame: &eframe::Frame,
        width: f32,
    ) {
        let _ = frame;
        let subtitle = match self.screen {
            Screen::Login => format!("v{} · 轻量后台版", env!("CARGO_PKG_VERSION")),
            Screen::Settings if self.feature_hub_mode => {
                format!("v{} · 功能与设置", env!("CARGO_PKG_VERSION"))
            }
            Screen::Settings => format!("v{} · 偏好设置", env!("CARGO_PKG_VERSION")),
            Screen::Launch => format!("v{} · 启动运行", env!("CARGO_PKG_VERSION")),
            Screen::SendFiles => format!("v{} · 发送文件", env!("CARGO_PKG_VERSION")),
        };

        let (row_rect, _) = ui.allocate_exact_size(Vec2::new(width, 32.0), Sense::hover());

        // Platform-familiar close button placement (top-left traffic light on macOS, top-right × elsewhere).
        let close_rect = if cfg!(target_os = "macos") {
            Rect::from_min_size(
                Pos2::new(row_rect.left() - 2.0, row_rect.center().y - 10.0),
                Vec2::splat(20.0),
            )
        } else {
            Rect::from_min_size(
                Pos2::new(row_rect.right() - 28.0, row_rect.top() + 2.0),
                Vec2::splat(28.0),
            )
        };
        // Entire top 56px strip (including outer margins) drags the window immediately on press!
        let drag_zone = Rect::from_min_max(Pos2::ZERO, Pos2::new(WIN_W, 56.0));
        let ptr_down_in_drag = ctx.input(|i| {
            i.pointer.primary_pressed()
                && i.pointer
                    .press_origin()
                    .is_some_and(|p| drag_zone.contains(p) && !close_rect.expand(6.0).contains(p))
        });
        if ptr_down_in_drag {
            #[cfg(target_os = "windows")]
            win32_window::begin_drag(frame);
            #[cfg(not(target_os = "windows"))]
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }

        // Title + subtitle
        if cfg!(target_os = "macos") {
            ui.painter().text(
                Pos2::new(row_rect.left() + 28.0, row_rect.center().y),
                Align2::LEFT_CENTER,
                "小米互联轻量版",
                FontId::proportional(17.5),
                TEXT_PRIMARY,
            );
            ui.painter().text(
                Pos2::new(row_rect.right(), row_rect.center().y + 0.5),
                Align2::RIGHT_CENTER,
                subtitle,
                FontId::proportional(11.5),
                TEXT_MUTED,
            );
        } else {
            ui.painter().text(
                Pos2::new(row_rect.left(), row_rect.center().y),
                Align2::LEFT_CENTER,
                "小米互联轻量版",
                FontId::proportional(19.0),
                TEXT_PRIMARY,
            );
            ui.painter().text(
                Pos2::new(close_rect.left() - 10.0, row_rect.center().y + 1.0),
                Align2::RIGHT_CENTER,
                subtitle,
                FontId::proportional(12.0),
                TEXT_MUTED,
            );
        }

        // Close button
        let close_resp = ui
            .interact(close_rect, ui.id().with("header_close"), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let c = close_rect.center();
        if cfg!(target_os = "macos") {
            let dot_fill = if close_resp.is_pointer_button_down_on() {
                Color32::from_rgb(204, 52, 46)
            } else {
                Color32::from_rgb(255, 95, 87)
            };
            ui.painter().circle_filled(c, 6.2, dot_fill);
            ui.painter().circle_stroke(
                c,
                6.2,
                Stroke::new(0.75_f32, Color32::from_rgb(224, 68, 62)),
            );
            if close_resp.hovered() {
                let d = 2.7_f32;
                let stroke = Stroke::new(1.25_f32, Color32::from_rgb(77, 0, 0));
                ui.painter().line_segment(
                    [Pos2::new(c.x - d, c.y - d), Pos2::new(c.x + d, c.y + d)],
                    stroke,
                );
                ui.painter().line_segment(
                    [Pos2::new(c.x + d, c.y - d), Pos2::new(c.x - d, c.y + d)],
                    stroke,
                );
            }
        } else {
            if close_resp.hovered() {
                ui.painter()
                    .rect_filled(close_rect, CornerRadius::same(6), BTN_SOFT_BG);
            }
            let d = 4.8_f32;
            let stroke = Stroke::new(
                1.6_f32,
                if close_resp.hovered() {
                    TEXT_PRIMARY
                } else {
                    TEXT_MUTED
                },
            );
            ui.painter().line_segment(
                [Pos2::new(c.x - d, c.y - d), Pos2::new(c.x + d, c.y + d)],
                stroke,
            );
            ui.painter().line_segment(
                [Pos2::new(c.x + d, c.y - d), Pos2::new(c.x - d, c.y + d)],
                stroke,
            );
        }
        if close_resp.clicked() {
            self.close_or_hide(ctx);
        }
    }

    fn render_step_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, width: f32) {
        let (track, _) = ui.allocate_exact_size(Vec2::new(width, 32.0), Sense::hover());
        ui.painter()
            .rect_filled(track, CornerRadius::same(9), STEP_TRACK_BG);

        let seg_w = (width - 6.0) / 3.0;
        let steps = [
            (Screen::Login, "1 账号登录", "● 账号登录"),
            (Screen::Settings, "2 偏好设置", "● 偏好设置"),
            (Screen::Launch, "3 启动运行", "3 启动运行"),
        ];
        let active_idx = match self.screen {
            Screen::Login => 0,
            Screen::Settings | Screen::SendFiles => 1,
            Screen::Launch => 2,
        };

        for (i, (target, label, done_label)) in steps.into_iter().enumerate() {
            let r = Rect::from_min_size(
                Pos2::new(track.left() + 3.0 + i as f32 * seg_w, track.top() + 3.0),
                Vec2::new(seg_w, 26.0),
            );
            let is_active = i == active_idx;
            let is_done = i < active_idx;
            if is_active {
                // Apple segmented control: floating white pill with subtle shadow.
                let shadow = Rect::from_min_size(
                    Pos2::new(r.left(), r.top() + 1.0),
                    r.size(),
                );
                ui.painter().rect_filled(
                    shadow,
                    CornerRadius::same(7),
                    Color32::from_black_alpha(16),
                );
                ui.painter()
                    .rect_filled(r, CornerRadius::same(7), Color32::WHITE);
                ui.painter().rect_stroke(
                    r,
                    CornerRadius::same(7),
                    Stroke::new(0.6_f32, Color32::from_black_alpha(14)),
                    StrokeKind::Inside,
                );
            }
            let fg = if is_active {
                TEXT_PRIMARY
            } else if is_done {
                GREEN_TEXT
            } else {
                TEXT_SECONDARY
            };
            let text = if is_done { done_label } else { label };
            ui.painter().text(
                r.center(),
                Align2::CENTER_CENTER,
                text,
                FontId::proportional(11.8),
                fg,
            );
            let resp = ui
                .interact(r, ui.id().with(("step_seg", i)), Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if resp.clicked() && target != self.screen {
                self.navigate(ctx, target, false);
            }
        }
    }

    fn render_login(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, width: f32) {
        self.render_step_bar(ui, ctx, width);
        ui.add_space(16.0);

        // Main centered soft card matching step-1-login.png (smoother rounded corners)
        let card_h = 264.0_f32;
        let (card_rect, _) = ui.allocate_exact_size(Vec2::new(width, card_h), Sense::hover());
        ui.painter()
            .rect_filled(card_rect, CornerRadius::same(18), CARD_BG);
        ui.painter().rect_stroke(
            card_rect,
            CornerRadius::same(18),
            Stroke::new(1.0_f32, CARD_BORDER),
            StrokeKind::Inside,
        );

        let child_rect = card_rect.shrink2(Vec2::new(20.0, 18.0));
        let mut child_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(child_rect)
                .layout(Layout::top_down(Align::Center)),
        );

        if let Some(acc) = self.account.clone()
            && !self.show_qr_panel
        {
            child_ui.add_space(10.0);
            let av_size = 76.0_f32;
            let (av_rect, _) = child_ui.allocate_exact_size(Vec2::splat(av_size), Sense::hover());
            if let Some(tex) = &self.avatar_tex {
                child_ui.painter().image(
                    tex.id(),
                    av_rect,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            } else {
                draw_default_avatar(&child_ui, av_rect);
            }
            child_ui.painter().circle_stroke(
                av_rect.center(),
                av_size * 0.5,
                Stroke::new(1.0_f32, CARD_BORDER),
            );

            child_ui.add_space(14.0);
            let name = acc.display_name();
            let galley = child_ui.painter().layout_no_wrap(
                name.clone(),
                FontId::proportional(19.0),
                TEXT_PRIMARY,
            );
            let row_w = 16.0 + galley.size().x;
            let (nr, _) = child_ui.allocate_exact_size(Vec2::new(row_w, 26.0), Sense::hover());
            child_ui
                .painter()
                .circle_filled(Pos2::new(nr.left() + 5.0, nr.center().y), 4.5, GREEN);
            child_ui.painter().galley(
                Pos2::new(nr.left() + 16.0, nr.center().y - galley.size().y * 0.5),
                galley,
                TEXT_PRIMARY,
            );

            child_ui.add_space(6.0);
            child_ui.label(
                RichText::new(format!("小米账号 ID：{} · 凭证就绪", acc.user_id))
                    .size(12.5)
                    .color(TEXT_MUTED),
            );

            child_ui.add_space(14.0);
            let pill_text = if self.devices.is_empty() {
                "纯 Rust 引擎就绪 · 剪贴板已开启".to_string()
            } else {
                format!(
                    "在线可互传设备：{} 台 · 剪贴板{}",
                    self.devices.len(),
                    if self.config.clipboard_sync_enabled {
                        "已开启"
                    } else {
                        "已关闭"
                    }
                )
            };
            let pill_rect = Rect::from_center_size(
                Pos2::new(child_rect.center().x, child_ui.cursor().top() + 14.0),
                Vec2::new((child_rect.width() - 28.0).min(276.0), 28.0),
            );
            child_ui.advance_cursor_after_rect(pill_rect);
            child_ui
                .painter()
                .rect_filled(pill_rect, CornerRadius::same(14), GREEN_BG);
            child_ui.painter().text(
                pill_rect.center(),
                Align2::CENTER_CENTER,
                pill_text,
                FontId::proportional(12.0),
                GREEN_TEXT,
            );
        } else {
            // QR Login panel (either logged out or user clicked "切换账号")
            if let Some(tex) = &self.qr_tex {
                let (qr_rect, _) = child_ui.allocate_exact_size(Vec2::splat(146.0), Sense::hover());
                child_ui.painter().rect_filled(
                    qr_rect.expand(4.0),
                    CornerRadius::same(8),
                    Color32::WHITE,
                );
                child_ui.painter().image(
                    tex.id(),
                    qr_rect,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            } else if self.preview_mode {
                draw_demo_qr(&mut child_ui, 146.0);
            } else {
                let (qr_rect, _) = child_ui.allocate_exact_size(Vec2::splat(134.0), Sense::hover());
                child_ui
                    .painter()
                    .rect_filled(qr_rect, CornerRadius::same(10), Color32::WHITE);
                child_ui.painter().rect_stroke(
                    qr_rect,
                    CornerRadius::same(10),
                    Stroke::new(1.0_f32, CARD_BORDER),
                    StrokeKind::Inside,
                );
                child_ui.painter().text(
                    qr_rect.center(),
                    Align2::CENTER_CENTER,
                    "点击下方按钮\n生成登录二维码",
                    FontId::proportional(12.0),
                    TEXT_MUTED,
                );
            }
            child_ui.add_space(10.0);
            child_ui.label(RichText::new(&self.qr_status).size(12.0).color(TEXT_MUTED));
            child_ui.add_space(10.0);
            if soft_button(
                &mut child_ui,
                "生成 / 刷新扫码二维码",
                Vec2::new(180.0, 32.0),
            )
            .clicked()
                && let Some(d) = &self.daemon
            {
                let _ = d.tx.try_send(DaemonCommand::StartQrLogin);
            }
        }

        // Centered quiet links: 切换账号 · 退出登录 · 刷新
        ui.add_space(16.0);
        if let Some(clicked) = centered_link_bar(ui, width, &["切换账号", "退出登录", "刷新"])
        {
            match clicked {
                0 => {
                    self.show_qr_panel = true;
                    if let Some(d) = &self.daemon {
                        let _ = d.tx.try_send(DaemonCommand::StartQrLogin);
                    }
                }
                1 => {
                    self.avatar_tex = None;
                    self.avatar_loaded_path = None;
                    self.show_qr_panel = false;
                    if let Some(d) = &self.daemon {
                        let _ = d.tx.try_send(DaemonCommand::Logout);
                    }
                }
                2 => {
                    if let Some(d) = &self.daemon {
                        let _ = d.tx.try_send(DaemonCommand::RefreshDevices);
                    }
                }
                _ => {}
            }
        }

        // Primary full-width CTA button
        ui.add_space(18.0);
        if primary_button(ui, "下一步：偏好设置 →", width, 46.0).clicked() {
            self.navigate(ctx, Screen::Settings, false);
        }

        ui.add_space(12.0);
        ui.allocate_ui_with_layout(
            Vec2::new(width, 20.0),
            Layout::top_down(Align::Center),
            |ui| {
                ui.label(
                    RichText::new("凭据保存在本机私有目录，零原厂依赖，不接触或上传任何密码")
                        .size(11.0)
                        .color(TEXT_MUTED),
                );
            },
        );
    }

    fn open_send_window(&mut self, ctx: &egui::Context) {
        if self.daemon.as_ref().is_some_and(|d| d.is_remote_ipc) {
            crate::ipc::spawn_send_window(&[]);
        } else {
            self.send_mode = SendUiMode::InApp;
            self.navigate(ctx, Screen::SendFiles, true);
            if let Some(d) = &self.daemon {
                let _ = d.tx.try_send(DaemonCommand::RefreshDevices);
            }
        }
    }

    /// Apple HIG macOS System Settings–style 3-tab Feature Hub:
    ///   1. 设备与传输 (Account status, live LAN devices, quick toggles, Send Files CTA)
    ///   2. 传输与剪贴板 (Save location + presets, File Transfer & Clipboard preferences)
    ///   3. 通用 (Device identity, System integration, Diagnostics / Logs / Updates, Quit)
    fn render_hub(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, width: f32) {
        paint_hub_tabs(ui, width, &mut self.hub_tab);
        ui.add_space(12.0);

        let pad = 14.0_f32;
        let row_h = 46.0_f32;
        let mut dirty = false;

        match self.hub_tab {
            HubTab::Devices => {
                // Account & live connection summary card
                let (acct_card, _) =
                    ui.allocate_exact_size(Vec2::new(width, 58.0), Sense::hover());
                paint_apple_card(ui, acct_card);

                // Circular avatar or crisp monogram badge
                let av_rect = Rect::from_min_size(
                    Pos2::new(acct_card.left() + pad, acct_card.center().y - 18.0),
                    Vec2::splat(36.0),
                );
                if let Some(tex) = &self.avatar_tex {
                    ui.painter().image(
                        tex.id(),
                        av_rect,
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        Color32::WHITE,
                    );
                } else {
                    draw_default_avatar(ui, av_rect);
                }

                let acct_name = self
                    .account
                    .as_ref()
                    .map(|a| a.display_name())
                    .unwrap_or_else(|| "未登录小米账号".into());
                let online_count = self.connected_peers.len();
                #[cfg(target_os = "macos")]
                let mirror_failed = self
                    .mirror_error
                    .is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(4));
                #[cfg(not(target_os = "macos"))]
                let mirror_failed = false;
                let (sub_text, sub_color) = if mirror_failed {
                    ("投屏请求未发送，请检查后台服务".into(), RED)
                } else if self.account.is_none() {
                    ("点击右侧完成扫码登录".to_string(), TEXT_MUTED)
                } else if online_count > 0 {
                    (format!("● 已连接 {online_count} 台设备"), GREEN_TEXT)
                } else if !self.devices.is_empty() {
                    (
                        format!("● 已发现 {} 台设备，正在建立连接…", self.devices.len()),
                        BLUE_LINK,
                    )
                } else {
                    (
                        "● 服务运行中，正在搜索附近设备…".to_string(),
                        TEXT_SECONDARY,
                    )
                };
                ui.painter().text(
                    Pos2::new(av_rect.right() + 12.0, acct_card.center().y - 8.5),
                    Align2::LEFT_CENTER,
                    acct_name,
                    FontId::proportional(14.0),
                    TEXT_PRIMARY,
                );
                ui.painter().text(
                    Pos2::new(av_rect.right() + 12.0, acct_card.center().y + 10.0),
                    Align2::LEFT_CENTER,
                    sub_text,
                    FontId::proportional(11.0),
                    sub_color,
                );
                let acct_btn = Rect::from_min_size(
                    Pos2::new(acct_card.right() - pad - 68.0, acct_card.center().y - 14.0),
                    Vec2::new(68.0, 28.0),
                );
                if paint_soft_button(ui, acct_btn, "账号管理", "hub_acct_mgr").clicked() {
                    self.navigate(ctx, Screen::Login, false);
                }

                ui.add_space(12.0);

                // Section: 附近与在线设备
                if paint_section_header(
                    ui,
                    width,
                    "附近与在线设备",
                    Some(("刷新", "hub_refresh_dev")),
                ) && let Some(d) = &self.daemon
                {
                    let _ = d.tx.try_send(DaemonCommand::RefreshDevices);
                }
                ui.add_space(2.0);

                let devs = self.devices.clone();
                let connected = self.connected_peers.clone();
                if devs.is_empty() {
                    let (empty_card, _) =
                        ui.allocate_exact_size(Vec2::new(width, 84.0), Sense::hover());
                    paint_apple_card(ui, empty_card);
                    ui.painter().text(
                        Pos2::new(empty_card.center().x, empty_card.top() + 22.0),
                        Align2::CENTER_CENTER,
                        "暂未发现附近的小米设备",
                        FontId::proportional(13.0),
                        TEXT_SECONDARY,
                    );
                    let subtitle = if cfg!(target_os = "macos") {
                        "请确保手机与 Mac 连接同一 Wi-Fi（或开启蓝牙使用跨网剪贴板）并登录同一小米账号"
                    } else {
                        "请确保手机/平板与本机处于同一 Wi-Fi 并已登录同一小米账号"
                    };
                    centered_caption(
                        ui,
                        empty_card.center() + Vec2::new(0., 13.),
                        width - 36.,
                        &subtitle.replace("（或", "\n（或"),
                        12.,
                        TEXT_SECONDARY,
                    );
                } else {
                    let visible = devs.len().min(3);
                    let dev_row_h = 54.0_f32;
                    let (dcard, _) = ui.allocate_exact_size(
                        Vec2::new(width, dev_row_h * visible as f32 + 4.0),
                        Sense::hover(),
                    );
                    paint_apple_card(ui, dcard);
                    let mut paint_row =
                        |ui: &mut egui::Ui, i: usize, ep: &DeviceEndpoint, r: Rect| {
                            if i > 0 {
                                ui.painter().line_segment(
                                    [
                                        Pos2::new(r.left() + pad, r.top()),
                                        Pos2::new(r.right() - pad, r.top()),
                                    ],
                                    Stroke::new(0.8_f32, DIVIDER),
                                );
                            }
                            let is_conn = connected.contains(&(ep.ip, ep.port));
                            let icon_rect = Rect::from_min_size(
                                Pos2::new(r.left() + pad, r.center().y - 16.0),
                                Vec2::splat(32.0),
                            );
                            draw_device_icon(ui, icon_rect, ep.device_type, is_conn);
                            let name_limit = if cfg!(target_os = "macos") && is_conn {
                                14
                            } else {
                                22
                            };
                            ui.painter().text(
                                Pos2::new(icon_rect.right() + 10.0, r.center().y - 8.5),
                                Align2::LEFT_CENTER,
                                ellipsize_path(&ep.name, name_limit),
                                FontId::proportional(13.0),
                                TEXT_PRIMARY,
                            );
                            let meta = if is_conn && ep.instance.starts_with("ble-live-") {
                                "● 蓝牙已连接 · 跨网文字剪贴板".into()
                            } else if is_conn {
                                format!("● 局域网已连接 · {}", ep.ip)
                            } else {
                                format!("已发现 · {}", ep.ip)
                            };
                            ui.painter().text(
                                Pos2::new(icon_rect.right() + 10.0, r.center().y + 9.5),
                                Align2::LEFT_CENTER,
                                meta,
                                FontId::proportional(11.0),
                                if is_conn { GREEN_TEXT } else { TEXT_MUTED },
                            );
                            let send_btn = Rect::from_min_size(
                                Pos2::new(r.right() - pad - 66.0, r.center().y - 14.0),
                                Vec2::new(66.0, 28.0),
                            );
                            #[cfg(target_os = "macos")]
                            if is_conn {
                                let mirror = Rect::from_min_size(
                                    send_btn.min - Vec2::new(62.0, 0.0),
                                    Vec2::new(56.0, 28.0),
                                );
                                if paint_soft_button(ui, mirror, "投屏", &format!("hub_mirror_{i}"))
                                    .clicked()
                                    && let Some(d) = &self.daemon
                                {
                                    let peer = std::net::SocketAddrV4::new(ep.ip, ep.port);
                                    self.mirror_error =
                                        d.tx.try_send(DaemonCommand::StartMirror(peer))
                                            .err()
                                            .map(|_| std::time::Instant::now());
                                    ctx.request_repaint();
                                    ctx.request_repaint_after(std::time::Duration::from_secs(4));
                                }
                            }
                            if paint_soft_button(ui, send_btn, "发文件", &format!("hub_send_{i}"))
                                .clicked()
                            {
                                self.open_send_window(ctx);
                            }
                        };
                    if cfg!(target_os = "macos") && devs.len() > visible {
                        let area = dcard.shrink2(Vec2::new(0.0, 2.0));
                        let mut list = ui.new_child(egui::UiBuilder::new().max_rect(area));
                        egui::ScrollArea::vertical()
                            .id_salt("hub_devices")
                            .show_rows(&mut list, dev_row_h, devs.len(), |ui, rows| {
                                for i in rows {
                                    let (r, _) = ui.allocate_exact_size(
                                        Vec2::new(ui.available_width(), dev_row_h),
                                        Sense::hover(),
                                    );
                                    paint_row(ui, i, &devs[i], r);
                                }
                            });
                    } else {
                        for (i, ep) in devs.iter().take(visible).enumerate() {
                            let y = dcard.top() + 2.0 + i as f32 * dev_row_h;
                            let r = Rect::from_min_size(
                                Pos2::new(dcard.left(), y),
                                Vec2::new(width, dev_row_h),
                            );
                            paint_row(ui, i, ep, r);
                        }
                    }
                }

                ui.add_space(12.0);

                // Section: 常用快捷开关
                let _ = paint_section_header(ui, width, "常用互联", None);
                ui.add_space(2.0);
                let (qcard, _) = ui.allocate_exact_size(
                    Vec2::new(width, row_h * 2.0 + 4.0),
                    Sense::hover(),
                );
                paint_apple_card(ui, qcard);
                let quick_rows: [(&str, &str, &mut bool, &str); 2] = [
                    (
                        "跨设备剪贴板同步",
                        if cfg!(target_os = "macos") {
                            "局域网同步文字与图片，蓝牙跨网同步文字"
                        } else {
                            "文字与图片双向实时同步到所有在线设备"
                        },
                        &mut self.config.clipboard_sync_enabled,
                        "hub_q_clip",
                    ),
                    (
                        "自动接收文件",
                        "无需弹窗确认，收到传输请求后直接保存",
                        &mut self.config.auto_accept_incoming,
                        "hub_q_auto",
                    ),
                ];
                for (i, (title, sub, val, id)) in quick_rows.into_iter().enumerate() {
                    let y = qcard.top() + 2.0 + i as f32 * row_h;
                    let r = Rect::from_min_size(Pos2::new(qcard.left(), y), Vec2::new(width, row_h));
                    if i > 0 {
                        ui.painter().line_segment(
                            [
                                Pos2::new(r.left() + pad, r.top()),
                                Pos2::new(r.right() - pad, r.top()),
                            ],
                            Stroke::new(0.8_f32, DIVIDER),
                        );
                    }
                    dirty |= paint_toggle_row(ui, r, pad, title, sub, val, id);
                }

                ui.add_space(16.0);
                if primary_button(ui, "发送文件…", width, 42.0).clicked() {
                    self.open_send_window(ctx);
                }
                ui.add_space(8.0);
                if let Some(idx) = centered_link_bar(
                    ui,
                    width,
                    &["打开接收目录", "收起至后台", "退出程序"],
                ) {
                    match idx {
                        0 => {
                            let _ = std::fs::create_dir_all(&self.config.receive_dir);
                            let _ = open::that(&self.config.receive_dir);
                        }
                        1 => {
                            self.save_config(ctx);
                            self.close_or_hide(ctx);
                        }
                        2 => {
                            self.persist_window_pos_sync(ctx);
                            if let Some(d) = &self.daemon {
                                d.send_shutdown_and_flush(std::time::Duration::from_millis(800));
                            }
                            self.allow_quit = true;
                            ctx.send_viewport_cmd(ViewportCommand::Close);
                        }
                        _ => {}
                    }
                }
            }

            HubTab::Transfer => {
                let open_label = if cfg!(target_os = "macos") {
                    "在访达中打开"
                } else {
                    "打开目录"
                };
                if paint_section_header(
                    ui,
                    width,
                    "文件保存位置",
                    Some((open_label, "hub_open_dir")),
                ) {
                    let _ = std::fs::create_dir_all(&self.config.receive_dir);
                    let _ = open::that(&self.config.receive_dir);
                }
                ui.add_space(2.0);

                // Card: Save Directory
                let (c1, _) = ui.allocate_exact_size(Vec2::new(width, 98.0), Sense::hover());
                paint_apple_card(ui, c1);
                let inner_w = width - pad * 2.0;
                let browse_w = 70.0_f32;
                let input_w = inner_w - browse_w - 8.0;
                let input_rect = Rect::from_min_size(
                    Pos2::new(c1.left() + pad, c1.top() + 12.0),
                    Vec2::new(input_w, 30.0),
                );
                let mut edit_ui = ui.new_child(egui::UiBuilder::new().max_rect(input_rect));
                let te = egui::TextEdit::singleline(&mut self.path_text)
                    .desired_width(input_w)
                    .font(FontId::proportional(12.0))
                    .vertical_align(Align::Center)
                    .margin(Margin::symmetric(10, 5));
                let te_resp = edit_ui.add_sized(Vec2::new(input_w, 30.0), te);
                if te_resp.changed() {
                    self.config.receive_dir = PathBuf::from(&self.path_text);
                    self.schedule_dir_exists_check(ctx, 250);
                }
                if te_resp.lost_focus() {
                    let typed = PathBuf::from(&self.path_text);
                    if self.config.receive_dir != typed {
                        self.config.receive_dir = typed;
                    }
                    self.save_config(ctx);
                }
                let browse_rect = Rect::from_min_size(
                    Pos2::new(input_rect.right() + 8.0, c1.top() + 12.0),
                    Vec2::new(browse_w, 30.0),
                );
                if paint_soft_button(ui, browse_rect, "选择…", "hub_browse_dir").clicked()
                    && let Some(dir) = rfd::FileDialog::new().pick_folder()
                {
                    self.path_text = dir.display().to_string();
                    self.config.receive_dir = dir;
                    self.save_config(ctx);
                }
                ui.painter().text(
                    Pos2::new(c1.left() + pad, c1.top() + 54.0),
                    Align2::LEFT_CENTER,
                    if self.dir_exists {
                        "● 目录已就绪"
                    } else {
                        "• 目录暂不存在，接收文件时将自动创建"
                    },
                    FontId::proportional(10.8),
                    if self.dir_exists { GREEN_TEXT } else { AMBER },
                );
                let presets = self.dir_presets.clone();
                let gap = 6.0_f32;
                let pw = (inner_w - gap * 3.0) / 4.0;
                for (i, (label, path)) in presets.into_iter().enumerate() {
                    let pr = Rect::from_min_size(
                        Pos2::new(c1.left() + pad + i as f32 * (pw + gap), c1.top() + 66.0),
                        Vec2::new(pw, 24.0),
                    );
                    if paint_preset_button(ui, pr, label, ("hub_preset_dir", i)).clicked() {
                        self.path_text = path.display().to_string();
                        self.config.receive_dir = path;
                        self.save_config(ctx);
                    }
                }

                ui.add_space(10.0);

                // Section: 文件传输
                let _ = paint_section_header(ui, width, "文件传输", None);
                ui.add_space(2.0);
                let (c2, _) = ui.allocate_exact_size(
                    Vec2::new(width, row_h * 4.0 + 4.0),
                    Sense::hover(),
                );
                paint_apple_card(ui, c2);
                let high_speed_sub = if cfg!(target_os = "macos") {
                    "默认局域网传输；开启后可接入手机热点提速"
                } else {
                    "默认优先局域网/热点；开启后大文件可切 P2P 提速"
                };
                let xfer_popup_sub = if cfg!(target_os = "macos") {
                    "传输完成或失败时显示 macOS 系统通知"
                } else {
                    "收发文件时在右下角显示圆角进度卡片"
                };
                let xfer_rows: [(&str, &str, &mut bool, &str); 4] = [
                    (
                        "自动接收文件",
                        "无需弹窗确认，收到请求后直接保存",
                        &mut self.config.auto_accept_incoming,
                        "hub_t_auto",
                    ),
                    (
                        "高速直连（Wi-Fi Direct）",
                        high_speed_sub,
                        &mut self.config.high_speed_transfer,
                        "hub_t_p2p",
                    ),
                    (
                        "接收完成后打开文件夹",
                        "批量接收结束后自动打开保存位置",
                        &mut self.config.auto_open_folder_on_receive,
                        "hub_t_open",
                    ),
                    (
                        if cfg!(target_os = "macos") {
                            "传输完成通知"
                        } else {
                            "传输进度悬浮窗"
                        },
                        xfer_popup_sub,
                        &mut self.config.show_transfer_popup,
                        "hub_t_popup",
                    ),
                ];
                for (i, (title, sub, val, id)) in xfer_rows.into_iter().enumerate() {
                    let y = c2.top() + 2.0 + i as f32 * row_h;
                    let r = Rect::from_min_size(Pos2::new(c2.left(), y), Vec2::new(width, row_h));
                    if i > 0 {
                        ui.painter().line_segment(
                            [
                                Pos2::new(r.left() + pad, r.top()),
                                Pos2::new(r.right() - pad, r.top()),
                            ],
                            Stroke::new(0.8_f32, DIVIDER),
                        );
                    }
                    dirty |= paint_toggle_row(ui, r, pad, title, sub, val, id);
                }

                ui.add_space(10.0);

                // Section: 跨设备剪贴板
                let _ = paint_section_header(ui, width, "跨设备剪贴板", None);
                ui.add_space(2.0);
                let (c3, _) = ui.allocate_exact_size(
                    Vec2::new(width, row_h * 2.0 + 4.0),
                    Sense::hover(),
                );
                paint_apple_card(ui, c3);
                let clip_popup_sub = if cfg!(target_os = "macos") {
                    "剪贴板收发时显示 macOS 系统通知"
                } else {
                    "剪贴板收发时在右下角短暂弹出圆角提示"
                };
                let clip_rows: [(&str, &str, &mut bool, &str); 2] = [
                    (
                        "跨设备剪贴板同步",
                        "文字与图片双向实时同步",
                        &mut self.config.clipboard_sync_enabled,
                        "hub_c_sync",
                    ),
                    (
                        "剪贴板同步通知",
                        clip_popup_sub,
                        &mut self.config.show_clipboard_popup,
                        "hub_c_popup",
                    ),
                ];
                for (i, (title, sub, val, id)) in clip_rows.into_iter().enumerate() {
                    let y = c3.top() + 2.0 + i as f32 * row_h;
                    let r = Rect::from_min_size(Pos2::new(c3.left(), y), Vec2::new(width, row_h));
                    if i > 0 {
                        ui.painter().line_segment(
                            [
                                Pos2::new(r.left() + pad, r.top()),
                                Pos2::new(r.right() - pad, r.top()),
                            ],
                            Stroke::new(0.8_f32, DIVIDER),
                        );
                    }
                    dirty |= paint_toggle_row(ui, r, pad, title, sub, val, id);
                }
            }

            HubTab::General => {
                // Section: 本机标识
                let _ = paint_section_header(ui, width, "本机标识", None);
                ui.add_space(2.0);
                let (dc, _) = ui.allocate_exact_size(Vec2::new(width, 72.0), Sense::hover());
                paint_apple_card(ui, dc);
                let inner_w = width - pad * 2.0;
                let restore_w = 76.0_f32;
                let dev_input_w = inner_w - restore_w - 8.0;
                let dev_input_rect = Rect::from_min_size(
                    Pos2::new(dc.left() + pad, dc.top() + 12.0),
                    Vec2::new(dev_input_w, 30.0),
                );
                let mut dev_edit_ui = ui.new_child(egui::UiBuilder::new().max_rect(dev_input_rect));
                let dev_te = egui::TextEdit::singleline(&mut self.device_name_text)
                    .char_limit(64)
                    .desired_width(dev_input_w)
                    .font(FontId::proportional(12.0))
                    .vertical_align(Align::Center)
                    .margin(Margin::symmetric(10, 5));
                let dev_resp = dev_edit_ui.add_sized(Vec2::new(dev_input_w, 30.0), dev_te);
                let dev_enter =
                    dev_resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let restore_rect = Rect::from_min_size(
                    Pos2::new(dev_input_rect.right() + 8.0, dc.top() + 12.0),
                    Vec2::new(restore_w, 30.0),
                );
                if paint_soft_button(ui, restore_rect, "恢复默认", "hub_restore_host").clicked() {
                    let host = AppConfig::default().device_name;
                    self.device_name_text = host.clone();
                    self.config.device_name = host;
                    self.save_config(ctx);
                } else if dev_resp.lost_focus() || dev_enter {
                    let trimmed_name = self.device_name_text.trim();
                    if trimmed_name.is_empty() || trimmed_name.chars().any(char::is_control) {
                        self.device_name_text = self.config.device_name.clone();
                    } else {
                        let trimmed: String = trimmed_name.chars().take(64).collect();
                        self.device_name_text = trimmed.clone();
                        if self.config.device_name != trimmed {
                            self.config.device_name = trimmed;
                            self.save_config(ctx);
                        }
                    }
                }
                ui.painter().text(
                    Pos2::new(dc.left() + pad, dc.top() + 56.0),
                    Align2::LEFT_CENTER,
                    "用于区分多台电脑，保存后将在下次重连生效",
                    FontId::proportional(10.8),
                    TEXT_MUTED,
                );

                ui.add_space(10.0);

                // Section: 系统集成
                let _ = paint_section_header(ui, width, "系统集成", None);
                ui.add_space(2.0);
                let show_shell_row = !cfg!(target_os = "macos");
                let show_tray_mode_row = !cfg!(target_os = "macos");
                let sys_rows_n = 2 + usize::from(show_shell_row) + usize::from(show_tray_mode_row);
                let (sc, _) = ui.allocate_exact_size(
                    Vec2::new(width, row_h * sys_rows_n as f32 + 4.0),
                    Sense::hover(),
                );
                paint_apple_card(ui, sc);
                let mut sys_rows: Vec<(&str, &str, &mut bool, &str)> = vec![
                    (
                        "开机自动启动",
                        "登录系统后后台静默运行",
                        &mut self.config.auto_start,
                        "hub_s_auto",
                    ),
                    (
                        if cfg!(target_os = "macos") {
                            "在菜单栏显示图标"
                        } else {
                            "在系统托盘显示图标"
                        },
                        if cfg!(target_os = "macos") {
                            "隐藏窗口后从顶部菜单栏随时唤起"
                        } else {
                            "隐藏后保留托盘入口以便随时唤起"
                        },
                        &mut self.config.show_tray_icon,
                        "hub_s_tray",
                    ),
                ];
                if show_shell_row {
                    sys_rows.push((
                        "右键菜单与「发送到」入口",
                        "注册资源管理器「发送到」与「显示更多选项」发送项",
                        &mut self.config.show_shell_menu,
                        "hub_s_shell",
                    ));
                }
                for (i, (title, sub, val, id)) in sys_rows.into_iter().enumerate() {
                    let y = sc.top() + 2.0 + i as f32 * row_h;
                    let r = Rect::from_min_size(Pos2::new(sc.left(), y), Vec2::new(width, row_h));
                    if i > 0 {
                        ui.painter().line_segment(
                            [
                                Pos2::new(r.left() + pad, r.top()),
                                Pos2::new(r.right() - pad, r.top()),
                            ],
                            Stroke::new(0.8_f32, DIVIDER),
                        );
                    }
                    dirty |= paint_toggle_row(ui, r, pad, title, sub, val, id);
                }
                if show_tray_mode_row {
                    let mode_idx = 2 + usize::from(show_shell_row);
                    let mode_row = Rect::from_min_size(
                        Pos2::new(sc.left(), sc.top() + 2.0 + mode_idx as f32 * row_h),
                        Vec2::new(width, row_h),
                    );
                    ui.painter().line_segment(
                        [
                            Pos2::new(mode_row.left() + pad, mode_row.top()),
                            Pos2::new(mode_row.right() - pad, mode_row.top()),
                        ],
                        Stroke::new(0.8_f32, DIVIDER),
                    );
                    dirty |= paint_tray_mode_row(ui, mode_row, pad, &mut self.config.tray_open_mode);
                }

                ui.add_space(10.0);

                // Section: 诊断与关于
                let _ = paint_section_header(ui, width, "诊断与关于", None);
                ui.add_space(2.0);
                let (ac, _) = ui.allocate_exact_size(
                    Vec2::new(width, row_h * 3.0 + 4.0),
                    Sense::hover(),
                );
                paint_apple_card(ui, ac);
                let r0 = Rect::from_min_size(
                    Pos2::new(ac.left(), ac.top() + 2.0),
                    Vec2::new(width, row_h),
                );
                if paint_nav_row(
                    ui,
                    r0,
                    pad,
                    "日志诊断与反馈",
                    "自动扫描连接、权限与传输异常",
                    None,
                    "hub_nav_diag",
                ) {
                    self.start_diagnostics(ctx);
                    self.show_diagnostics_modal = true;
                }
                let r1 = Rect::from_min_size(
                    Pos2::new(ac.left(), ac.top() + 2.0 + row_h),
                    Vec2::new(width, row_h),
                );
                ui.painter().line_segment(
                    [
                        Pos2::new(r1.left() + pad, r1.top()),
                        Pos2::new(r1.right() - pad, r1.top()),
                    ],
                    Stroke::new(0.8_f32, DIVIDER),
                );
                if paint_nav_row(
                    ui,
                    r1,
                    pad,
                    "运行日志",
                    "查看后台服务实时运行记录",
                    None,
                    "hub_nav_logs",
                ) {
                    self.show_logs_modal = true;
                }
                let r2 = Rect::from_min_size(
                    Pos2::new(ac.left(), ac.top() + 2.0 + row_h * 2.0),
                    Vec2::new(width, row_h),
                );
                ui.painter().line_segment(
                    [
                        Pos2::new(r2.left() + pad, r2.top()),
                        Pos2::new(r2.right() - pad, r2.top()),
                    ],
                    Stroke::new(0.8_f32, DIVIDER),
                );
                let upd_right = if self.update_checking {
                    Some(("正在检查…".to_string(), TEXT_MUTED))
                } else if let Some(ref info) = self.update_available {
                    Some((format!("新版本 {}", info.tag), BLUE_LINK))
                } else if let Some((ref msg, col, _)) = self.update_status_banner {
                    Some((msg.clone(), col))
                } else {
                    Some((format!("v{}", env!("CARGO_PKG_VERSION")), TEXT_MUTED))
                };
                if paint_nav_row(
                    ui,
                    r2,
                    pad,
                    "检查更新",
                    "检查 GitHub Releases 新版本",
                    upd_right.as_ref().map(|(s, c)| (s.as_str(), *c)),
                    "hub_nav_upd",
                ) {
                    if let Some(info) = self.update_available.clone() {
                        if let Err(err) = spawn_update_window_process(&info) {
                            tracing::warn!("spawn update window failed: {err:#}");
                        }
                    } else if !self.update_checking {
                        self.start_update_check(ctx, true);
                    }
                }

                ui.add_space(12.0);
                // Quiet destructive quit button
                let (qrect, qresp) = ui.allocate_exact_size(Vec2::new(width, 36.0), Sense::click());
                let qresp = qresp.on_hover_cursor(egui::CursorIcon::PointingHand);
                let draw_q = if qresp.is_pointer_button_down_on() {
                    qrect.shrink2(Vec2::new(1.5, 1.0))
                } else {
                    qrect
                };
                ui.painter().rect_filled(
                    draw_q,
                    CornerRadius::same(10),
                    if qresp.hovered() {
                        Color32::from_rgb(254, 226, 226)
                    } else {
                        CARD_BG
                    },
                );
                ui.painter().rect_stroke(
                    draw_q,
                    CornerRadius::same(10),
                    Stroke::new(0.8_f32, CARD_BORDER),
                    StrokeKind::Inside,
                );
                ui.painter().text(
                    draw_q.center(),
                    Align2::CENTER_CENTER,
                    "退出小米互联轻量版",
                    FontId::proportional(13.0),
                    RED,
                );
                if qresp.clicked() {
                    self.persist_window_pos_sync(ctx);
                    if let Some(d) = &self.daemon {
                        d.send_shutdown_and_flush(std::time::Duration::from_millis(800));
                    }
                    self.allow_quit = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }

        if dirty {
            self.save_config(ctx);
        }
    }

    fn render_settings(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, width: f32) {
        if self.feature_hub_mode {
            self.render_hub(ui, ctx, width);
            return;
        }
        self.render_step_bar(ui, ctx, width);

        ui.add_space(6.0);

        // Middle cards scroll when the window is clamped into a small work
        // area (e.g. 1080p @ 150% DPI); the header/top block above and the
        // caption + CTA + link bar + update footer below stay fixed.
        // footer_reserve_h = fixed block below the scroll area:
        //   6 (space) + 14 (caption) + 5 + 38 (CTA) + 6 + 22 (link bar)
        //   + 2 + 18 (update footer) = 111 logical points.
        let footer_reserve_h = 111.0_f32;
        let show_shell_row = !cfg!(target_os = "macos");
        let show_tray_mode_row = !cfg!(target_os = "macos");
        let sys_row_count = 2 + usize::from(show_shell_row) + usize::from(show_tray_mode_row);
        let row_h = 46.0_f32;
        let dev_card_h = 92.0_f32;
        let card1_h = 124.0_f32;
        let c2_h = row_h * 6.0 + 4.0;
        let c3_h = row_h * sys_row_count as f32 + 4.0;
        // Cards content height computed directly from actual card heights so footer hugs cards cleanly.
        let cards_h = dev_card_h + 6.0 + card1_h + 6.0 + c2_h + 6.0 + c3_h;
        let avail_h = (ui.available_height() - footer_reserve_h)
            .max(180.0)
            .min(cards_h);
        let mut dirty = false;
        egui::ScrollArea::vertical()
            .id_salt("settings_cards_scroll")
            .auto_shrink([false, false])
            .max_height(avail_h)
            .show(ui, |ui| {
                // Card 0: 本机设备名称 (editable; persisted via save_config)
                let (dc, _) = ui.allocate_exact_size(Vec2::new(width, dev_card_h), Sense::hover());
                ui.painter()
                    .rect_filled(dc, CornerRadius::same(12), CARD_BG);
                ui.painter().rect_stroke(
                    dc,
                    CornerRadius::same(12),
                    Stroke::new(0.8_f32, CARD_BORDER),
                    StrokeKind::Inside,
                );
                let pad = 14.0_f32;
                let inner_w = width - pad * 2.0;
                ui.painter().text(
                    Pos2::new(dc.left() + pad, dc.top() + 19.0),
                    Align2::LEFT_CENTER,
                    "本机设备名称",
                    FontId::proportional(13.0),
                    TEXT_PRIMARY,
                );
                ui.painter().text(
                    Pos2::new(dc.right() - pad, dc.top() + 19.0),
                    Align2::RIGHT_CENTER,
                    "用于区分多台电脑",
                    FontId::proportional(11.0),
                    TEXT_MUTED,
                );
                let restore_w = 76.0_f32;
                let dev_input_w = inner_w - restore_w - 8.0;
                let dev_input_rect = Rect::from_min_size(
                    Pos2::new(dc.left() + pad, dc.top() + 34.0),
                    Vec2::new(dev_input_w, 30.0),
                );
                let mut dev_edit_ui = ui.new_child(egui::UiBuilder::new().max_rect(dev_input_rect));
                let dev_te = egui::TextEdit::singleline(&mut self.device_name_text)
                    .char_limit(64)
                    .desired_width(dev_input_w)
                    .font(FontId::proportional(12.0))
                    .vertical_align(Align::Center)
                    .margin(Margin::symmetric(10, 5));
                let dev_resp = dev_edit_ui.add_sized(Vec2::new(dev_input_w, 30.0), dev_te);
                let dev_enter =
                    dev_resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                // Resolve the restore button before the lost-focus save:
                // clicking it also makes the text field lose focus in the
                // same frame, and handling lost_focus first would save the
                // typed name (one refresh) only to overwrite it with the
                // hostname (a second save/refresh). The rects are disjoint,
                // so painting the button here changes nothing visually.
                let restore_rect = Rect::from_min_size(
                    Pos2::new(dev_input_rect.right() + 8.0, dc.top() + 34.0),
                    Vec2::new(restore_w, 30.0),
                );
                let restore_clicked =
                    paint_soft_button(ui, restore_rect, "恢复主机名", "btn_restore_hostname")
                        .clicked();
                if restore_clicked {
                    // Skip any same-frame lost_focus/Enter save; the final
                    // (and only) saved value is the hostname.
                    let host = AppConfig::default().device_name;
                    self.device_name_text = host.clone();
                    self.config.device_name = host;
                    self.save_config(ctx);
                } else if dev_resp.lost_focus() || dev_enter {
                    // Same rule as the daemon's `sanitize_updated_config`:
                    // trim, then reject empty or control-character names
                    // (rolling the text field back to the current config
                    // value instead of saving a name the daemon would
                    // silently revert), otherwise keep at most 64 chars.
                    let trimmed_name = self.device_name_text.trim();
                    if trimmed_name.is_empty() || trimmed_name.chars().any(char::is_control) {
                        self.device_name_text = self.config.device_name.clone();
                    } else {
                        let trimmed: String = trimmed_name.chars().take(64).collect();
                        self.device_name_text = trimmed.clone();
                        if self.config.device_name != trimmed {
                            self.config.device_name = trimmed;
                            self.save_config(ctx);
                        }
                    }
                }
                ui.painter().text(
                    Pos2::new(dc.left() + pad, dc.top() + 78.0),
                    Align2::LEFT_CENTER,
                    "保存后将在下次连接或重新发现设备时生效",
                    FontId::proportional(10.8),
                    TEXT_MUTED,
                );

                ui.add_space(6.0);

                // Card 1: 接收文件存储位置 (exact fixed geometry, zero clipping!)
                let (c1, _) = ui.allocate_exact_size(Vec2::new(width, card1_h), Sense::hover());
                ui.painter()
                    .rect_filled(c1, CornerRadius::same(12), CARD_BG);
                ui.painter().rect_stroke(
                    c1,
                    CornerRadius::same(12),
                    Stroke::new(0.8_f32, CARD_BORDER),
                    StrokeKind::Inside,
                );
                let pad = 14.0_f32;
                let inner_w = width - pad * 2.0;

                // Top row of card 1
                ui.painter().text(
                    Pos2::new(c1.left() + pad, c1.top() + 19.0),
                    Align2::LEFT_CENTER,
                    "接收文件存储位置",
                    FontId::proportional(13.0),
                    TEXT_PRIMARY,
                );
                let open_rect = Rect::from_min_size(
                    Pos2::new(c1.right() - pad - 60.0, c1.top() + 7.0),
                    Vec2::new(60.0, 24.0),
                );
                let open_resp = ui
                    .interact(open_rect, ui.id().with("open_dir_lnk"), Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                ui.painter().text(
                    Pos2::new(open_rect.right(), open_rect.center().y),
                    Align2::RIGHT_CENTER,
                    "打开目录",
                    FontId::proportional(12.0),
                    if open_resp.hovered() {
                        BLUE_HOVER
                    } else {
                        BLUE_LINK
                    },
                );
                if open_resp.clicked() {
                    let _ = std::fs::create_dir_all(&self.config.receive_dir);
                    let _ = open::that(&self.config.receive_dir);
                }

                // Input + Browse row
                let browse_w = 72.0_f32;
                let input_w = inner_w - browse_w - 8.0;
                let input_rect = Rect::from_min_size(
                    Pos2::new(c1.left() + pad, c1.top() + 36.0),
                    Vec2::new(input_w, 30.0),
                );
                let mut edit_ui = ui.new_child(egui::UiBuilder::new().max_rect(input_rect));
                let te = egui::TextEdit::singleline(&mut self.path_text)
                    .desired_width(input_w)
                    .font(FontId::proportional(12.0))
                    .vertical_align(Align::Center)
                    .margin(Margin::symmetric(10, 5));
                let te_resp = edit_ui.add_sized(Vec2::new(input_w, 30.0), te);
                if te_resp.changed() {
                    self.config.receive_dir = PathBuf::from(&self.path_text);
                    self.schedule_dir_exists_check(ctx, 250);
                }
                if te_resp.lost_focus() {
                    let typed = PathBuf::from(&self.path_text);
                    if self.config.receive_dir != typed {
                        self.config.receive_dir = typed;
                    }
                    self.save_config(ctx);
                }

                let browse_rect = Rect::from_min_size(
                    Pos2::new(input_rect.right() + 8.0, c1.top() + 36.0),
                    Vec2::new(browse_w, 30.0),
                );
                if paint_soft_button(ui, browse_rect, "浏览...", "btn_browse_dir").clicked()
                    && let Some(dir) = rfd::FileDialog::new().pick_folder()
                {
                    self.path_text = dir.display().to_string();
                    self.config.receive_dir = dir;
                    self.save_config(ctx);
                }

                // Exists hint (cached — zero per-frame disk I/O!)
                let exists = self.dir_exists;
                ui.painter().text(
                    Pos2::new(c1.left() + pad, c1.top() + 79.0),
                    Align2::LEFT_CENTER,
                    if exists {
                        "● 目录已就绪，接收的文件将保存在此处"
                    } else {
                        "• 目录暂不存在，接收文件时将自动创建"
                    },
                    FontId::proportional(10.8),
                    if exists { GREEN_TEXT } else { AMBER },
                );

                // 4 Quick Preset Buttons (cached once at startup)
                let presets = self.dir_presets.clone();
                let gap = 6.0_f32;
                let pw = (inner_w - gap * 3.0) / 4.0;
                for (i, (label, path)) in presets.into_iter().enumerate() {
                    let pr = Rect::from_min_size(
                        Pos2::new(c1.left() + pad + i as f32 * (pw + gap), c1.top() + 92.0),
                        Vec2::new(pw, 24.0),
                    );
                    if paint_preset_button(ui, pr, label, ("preset_dir", i)).clicked() {
                        self.path_text = path.display().to_string();
                        self.config.receive_dir = path;
                        self.save_config(ctx);
                    }
                }

                ui.add_space(6.0);

                // Card 2: Feature toggles (concise Apple-style copy, honest about macOS status)
                let (c2, _) = ui.allocate_exact_size(Vec2::new(width, c2_h), Sense::hover());
                ui.painter()
                    .rect_filled(c2, CornerRadius::same(12), CARD_BG);
                ui.painter().rect_stroke(
                    c2,
                    CornerRadius::same(12),
                    Stroke::new(0.8_f32, CARD_BORDER),
                    StrokeKind::Inside,
                );
                let clip_popup_sub = if cfg!(target_os = "macos") {
                    "剪贴板收发时显示 macOS 系统通知"
                } else {
                    "剪贴板收发时在右下角短暂弹出圆角提示"
                };
                let high_speed_sub = if cfg!(target_os = "macos") {
                    "默认局域网传输；开启后可接入手机热点提速"
                } else {
                    "默认优先局域网/热点；开启后大文件可切 P2P 提速"
                };
                let xfer_popup_sub = if cfg!(target_os = "macos") {
                    "传输完成或失败时显示 macOS 系统通知"
                } else {
                    "收发文件时在右下角显示圆角进度卡片"
                };
                let feat_rows: [(&str, &str, &mut bool, &str); 6] = [
                    (
                        "跨设备剪贴板同步",
                        "文字与图片双向实时同步",
                        &mut self.config.clipboard_sync_enabled,
                        "tg_clip",
                    ),
                    (
                        "剪贴板同步提示",
                        clip_popup_sub,
                        &mut self.config.show_clipboard_popup,
                        "tg_clip_popup",
                    ),
                    (
                        "自动接收文件",
                        "无需确认，收到请求后直接保存",
                        &mut self.config.auto_accept_incoming,
                        "tg_auto_acc",
                    ),
                    (
                        "高速直连（Wi-Fi Direct）",
                        high_speed_sub,
                        &mut self.config.high_speed_transfer,
                        "tg_high_speed",
                    ),
                    (
                        "传输进度悬浮窗",
                        xfer_popup_sub,
                        &mut self.config.show_transfer_popup,
                        "tg_popup",
                    ),
                    (
                        "接收完成后打开文件夹",
                        "批量接收结束后自动显示保存目录",
                        &mut self.config.auto_open_folder_on_receive,
                        "tg_open_dir",
                    ),
                ];
                for (i, (title, sub, val, id)) in feat_rows.into_iter().enumerate() {
                    let y = c2.top() + 2.0 + i as f32 * row_h;
                    let r = Rect::from_min_size(Pos2::new(c2.left(), y), Vec2::new(width, row_h));
                    if i > 0 {
                        ui.painter().line_segment(
                            [
                                Pos2::new(r.left() + pad, r.top()),
                                Pos2::new(r.right() - pad, r.top()),
                            ],
                            Stroke::new(0.8_f32, DIVIDER),
                        );
                    }
                    dirty |= paint_toggle_row(ui, r, pad, title, sub, val, id);
                }

                ui.add_space(6.0);

                // Card 3: System toggles (+ Tray icon open mode sliding switch on Windows/Linux)
                let (c3, _) = ui.allocate_exact_size(Vec2::new(width, c3_h), Sense::hover());
                ui.painter()
                    .rect_filled(c3, CornerRadius::same(12), CARD_BG);
                ui.painter().rect_stroke(
                    c3,
                    CornerRadius::same(12),
                    Stroke::new(0.8_f32, CARD_BORDER),
                    StrokeKind::Inside,
                );
                let mut sys_rows: Vec<(&str, &str, &mut bool, &str)> = vec![
                    (
                        "开机自动启动",
                        "登录系统后后台静默运行（默认开启）",
                        &mut self.config.auto_start,
                        "tg_autostart",
                    ),
                    (
                        "在菜单栏显示图标",
                        "隐藏后保留菜单栏入口以便随时唤起",
                        &mut self.config.show_tray_icon,
                        "tg_tray",
                    ),
                ];
                if show_shell_row {
                    sys_rows.push((
                        "右键菜单与「发送到」入口",
                        "注册资源管理器「发送到」与「显示更多选项」发送项",
                        &mut self.config.show_shell_menu,
                        "tg_shell_menu",
                    ));
                }
                for (i, (title, sub, val, id)) in sys_rows.into_iter().enumerate() {
                    let y = c3.top() + 2.0 + i as f32 * row_h;
                    let r = Rect::from_min_size(Pos2::new(c3.left(), y), Vec2::new(width, row_h));
                    if i > 0 {
                        ui.painter().line_segment(
                            [
                                Pos2::new(r.left() + pad, r.top()),
                                Pos2::new(r.right() - pad, r.top()),
                            ],
                            Stroke::new(0.8_f32, DIVIDER),
                        );
                    }
                    dirty |= paint_toggle_row(ui, r, pad, title, sub, val, id);
                }
                if show_tray_mode_row {
                    let mode_idx = 2 + usize::from(show_shell_row);
                    let mode_row = Rect::from_min_size(
                        Pos2::new(c3.left(), c3.top() + 2.0 + mode_idx as f32 * row_h),
                        Vec2::new(width, row_h),
                    );
                    ui.painter().line_segment(
                        [
                            Pos2::new(mode_row.left() + pad, mode_row.top()),
                            Pos2::new(mode_row.right() - pad, mode_row.top()),
                        ],
                        Stroke::new(0.8_f32, DIVIDER),
                    );
                    dirty |= paint_tray_mode_row(ui, mode_row, pad, &mut self.config.tray_open_mode);
                }
            });
        if dirty {
            self.save_config(ctx);
        }

        // Caption + Primary CTA + Footer links
        ui.add_space(6.0);
        ui.allocate_ui_with_layout(
            Vec2::new(width, 14.0),
            Layout::top_down(Align::Center),
            |ui| {
                ui.label(
                    RichText::new("所有功能开关即时生效并自动保存")
                        .size(10.8)
                        .color(TEXT_MUTED),
                );
            },
        );

        ui.add_space(5.0);
        let cta_label = if self.feature_hub_mode {
            "保存并收起至后台"
        } else {
            "下一步：启动运行 →"
        };
        if primary_button(ui, cta_label, width, 38.0).clicked() {
            self.save_config(ctx);
            if self.feature_hub_mode {
                self.close_or_hide(ctx);
            } else {
                self.navigate(ctx, Screen::Launch, false);
            }
        }

        ui.add_space(6.0);
        if self.feature_hub_mode {
            if let Some(idx) = centered_link_bar(
                ui,
                width,
                &["局域网设备", "解析日志", "运行日志", "退出程序"],
            ) {
                match idx {
                    0 => {
                        self.show_devices_modal = true;
                        if let Some(d) = &self.daemon {
                            let _ = d.tx.try_send(DaemonCommand::RefreshDevices);
                        }
                    }
                    1 => {
                        self.start_diagnostics(ctx);
                        self.show_diagnostics_modal = true;
                    }
                    2 => self.show_logs_modal = true,
                    3 => {
                        self.persist_window_pos_sync(ctx);
                        if let Some(d) = &self.daemon {
                            d.send_shutdown_and_flush(std::time::Duration::from_millis(800));
                        }
                        self.allow_quit = true;
                        ctx.send_viewport_cmd(ViewportCommand::Close);
                    }
                    _ => {}
                }
            }
        } else if let Some(0) = centered_link_bar(ui, width, &["← 返回账号登录"]) {
            self.navigate(ctx, Screen::Login, false);
        }
        ui.add_space(2.0);
        self.render_check_update_footer(ui, ctx, width);
    }

    fn render_launch(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, width: f32) {
        self.render_step_bar(ui, ctx, width);
        ui.add_space(20.0);

        // Centered green circle checkmark matching step-3-launch.png
        let (cr, _) = ui.allocate_exact_size(Vec2::new(width, 68.0), Sense::hover());
        let center = cr.center();
        ui.painter().circle_filled(center, 31.0, GREEN_BG);
        ui.painter()
            .circle_stroke(center, 31.0, Stroke::new(1.5_f32, GREEN_BORDER));
        let ck_stroke = Stroke::new(3.2_f32, GREEN_TEXT);
        ui.painter().line_segment(
            [
                Pos2::new(center.x - 11.0, center.y + 1.0),
                Pos2::new(center.x - 3.0, center.y + 9.0),
            ],
            ck_stroke,
        );
        ui.painter().line_segment(
            [
                Pos2::new(center.x - 3.0, center.y + 9.0),
                Pos2::new(center.x + 12.0, center.y - 8.0),
            ],
            ck_stroke,
        );

        ui.add_space(10.0);
        ui.allocate_ui_with_layout(
            Vec2::new(width, 46.0),
            Layout::top_down(Align::Center),
            |ui| {
                ui.label(
                    RichText::new("准备就绪，启动轻量服务")
                        .size(19.0)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(if cfg!(target_os = "macos") {
                        "启动后关闭窗口，静默驻留菜单栏后台"
                    } else {
                        "启动后关闭本窗口并静默驻留后台（实测约 ~22 MB）"
                    })
                    .size(12.0)
                    .color(TEXT_MUTED),
                );
            },
        );

        ui.add_space(14.0);

        // Summary card: 4 fixed rows with clipped/elided values (ZERO overlap!)
        let row_h = 37.0_f32;
        let (card, _) = ui.allocate_exact_size(Vec2::new(width, row_h * 4.0 + 4.0), Sense::hover());
        ui.painter()
            .rect_filled(card, CornerRadius::same(14), CARD_BG);
        ui.painter().rect_stroke(
            card,
            CornerRadius::same(14),
            Stroke::new(0.8_f32, CARD_BORDER),
            StrokeKind::Inside,
        );
        let pad = 16.0_f32;
        let acc_label = self
            .account
            .as_ref()
            .map(|a| a.display_name())
            .unwrap_or_else(|| "未登录".into());
        let dir_label = ellipsize_path(&self.config.receive_dir.display().to_string(), 30);
        let tray_label = format!(
            "{} · {}",
            if self.config.auto_start {
                "自启开启"
            } else {
                "自启关闭"
            },
            if cfg!(target_os = "macos") {
                if self.config.show_tray_icon {
                    "菜单栏显示"
                } else {
                    "菜单栏隐藏"
                }
            } else if self.config.show_tray_icon {
                "托盘显示"
            } else {
                "托盘隐藏"
            }
        );
        let engine_label = if self.devices.is_empty() {
            "纯 Rust 就绪 · 等待设备发现".to_string()
        } else {
            format!("纯 Rust 就绪 · 在线 {} 台设备", self.devices.len())
        };
        let rows = [
            ("登录账号", acc_label, TEXT_PRIMARY),
            ("接收目录", dir_label, TEXT_PRIMARY),
            (
                if cfg!(target_os = "macos") {
                    "启动与菜单栏"
                } else {
                    "启动与托盘"
                },
                tray_label,
                TEXT_PRIMARY,
            ),
            ("独立引擎", engine_label, GREEN_TEXT),
        ];
        for (i, (k, v, vc)) in rows.into_iter().enumerate() {
            let y = card.top() + 2.0 + i as f32 * row_h;
            let r = Rect::from_min_size(Pos2::new(card.left(), y), Vec2::new(width, row_h));
            if i > 0 {
                ui.painter().line_segment(
                    [
                        Pos2::new(r.left() + pad, r.top()),
                        Pos2::new(r.right() - pad, r.top()),
                    ],
                    Stroke::new(0.8_f32, DIVIDER),
                );
            }
            ui.painter().text(
                Pos2::new(r.left() + pad, r.center().y),
                Align2::LEFT_CENTER,
                k,
                FontId::proportional(12.5),
                TEXT_MUTED,
            );
            ui.painter().text(
                Pos2::new(r.right() - pad, r.center().y),
                Align2::RIGHT_CENTER,
                v,
                FontId::proportional(12.5),
                vc,
            );
        }

        ui.add_space(16.0);
        ui.allocate_ui_with_layout(
            Vec2::new(width, 20.0),
            Layout::top_down(Align::Center),
            |ui| {
                ui.label(
                    RichText::new("● 零原厂依赖 · 跨设备剪贴板同步将一并启动")
                        .size(12.0)
                        .color(GREEN_TEXT),
                );
            },
        );

        ui.add_space(14.0);
        if primary_button(ui, "启动服务并关闭窗口", width, 46.0).clicked() {
            self.config.setup_completed = true;
            self.save_config(ctx);
            if let Some(d) = &self.daemon {
                let _ = d.tx.try_send(DaemonCommand::StartService);
            }
            self.feature_hub_mode = true;
            self.screen = Screen::Settings;
            self.close_or_hide(ctx);
        }

        ui.add_space(12.0);
        if let Some(0) = centered_link_bar(ui, width, &["← 返回偏好设置"]) {
            self.navigate(ctx, Screen::Settings, false);
        }
    }

    /// Compact Apple HIG floating Drop Pocket for macOS (auto-pops on Finder drag,
    /// sits top-center AlwaysOnTop, instant-sends when 1 device is online).
    #[cfg(target_os = "macos")]
    fn render_macos_drop_pocket(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        width: f32,
    ) {
        // 1. Capture any files dropped on this frame.
        let mut frame_dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        let hovering_drop = ctx.input(|i| !i.raw.hovered_files.is_empty());
        let drop_pointer_pos = ctx.input(|i| i.pointer.hover_pos().or(i.pointer.interact_pos()));

        // Resolve preferred target device (prefer connected peers over merely discovered).
        let connected_devs: Vec<DeviceEndpoint> = self
            .devices
            .iter()
            .filter(|ep| self.connected_peers.contains(&(ep.ip, ep.port)))
            .cloned()
            .collect();
        let active_devices = if !connected_devs.is_empty() {
            connected_devs
        } else {
            self.devices.clone()
        };
        let single_target = if active_devices.len() == 1 {
            Some(active_devices[0].clone())
        } else {
            None
        };

        // 2. Compact draggable header: brand badge + dynamic title + circular `•••` & `×`.
        let (hdr, _) = ui.allocate_exact_size(Vec2::new(width, 32.0), Sense::hover());
        let close_rect = Rect::from_min_size(
            Pos2::new(hdr.right() - 26.0, hdr.center().y - 13.0),
            Vec2::splat(26.0),
        );
        let more_rect = Rect::from_min_size(
            Pos2::new(close_rect.left() - 32.0, hdr.center().y - 13.0),
            Vec2::splat(26.0),
        );
        let drag_zone = Rect::from_min_max(Pos2::ZERO, Pos2::new(SEND_WIN_W, 48.0));
        let ptr_down_in_drag = ctx.input(|i| {
            i.pointer.primary_pressed()
                && i.pointer.press_origin().is_some_and(|p| {
                    drag_zone.contains(p)
                        && !close_rect.expand(4.0).contains(p)
                        && !more_rect.expand(4.0).contains(p)
                })
        });
        if ptr_down_in_drag {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }

        // Brand mini pill icon
        let badge_c = Pos2::new(hdr.left() + 11.0, hdr.center().y);
        ui.painter().circle_filled(badge_c, 10.0, BLUE);
        ui.painter().text(
            badge_c,
            Align2::CENTER_CENTER,
            "⚡",
            FontId::proportional(11.5),
            Color32::WHITE,
        );

        let hdr_title = if hovering_drop {
            if single_target.is_some() {
                "松手立即发送"
            } else {
                "松手添加文件"
            }
        } else if self.send_awaiting_result {
            "正在发送…"
        } else {
            "小米闪传"
        };
        ui.painter().text(
            Pos2::new(hdr.left() + 28.0, hdr.center().y),
            Align2::LEFT_CENTER,
            hdr_title,
            FontId::proportional(14.5),
            TEXT_PRIMARY,
        );

        // `•••` circular Settings button
        let more_resp = ui
            .interact(more_rect, ui.id().with("pocket_more"), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("打开主界面与设置");
        ui.painter().circle_filled(
            more_rect.center(),
            13.0,
            if more_resp.hovered() {
                BTN_SOFT_HOVER
            } else {
                STEP_TRACK_BG
            },
        );
        for dx in [-4.0_f32, 0.0, 4.0] {
            ui.painter().circle_filled(
                Pos2::new(more_rect.center().x + dx, more_rect.center().y),
                1.4,
                TEXT_SECONDARY,
            );
        }
        if more_resp.clicked() {
            if self.daemon.as_ref().is_some_and(|d| d.is_remote_ipc) {
                crate::ipc::spawn_settings_window();
            } else {
                self.navigate(ctx, Screen::Settings, true);
            }
        }

        // `×` circular Close button
        let close_resp = ui
            .interact(close_rect, ui.id().with("pocket_close"), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("关闭浮窗");
        ui.painter().circle_filled(
            close_rect.center(),
            13.0,
            if close_resp.hovered() {
                BTN_SOFT_HOVER
            } else {
                STEP_TRACK_BG
            },
        );
        let cc = close_rect.center();
        let d = 4.0_f32;
        let x_st = Stroke::new(1.5_f32, TEXT_SECONDARY);
        ui.painter()
            .line_segment([Pos2::new(cc.x - d, cc.y - d), Pos2::new(cc.x + d, cc.y + d)], x_st);
        ui.painter()
            .line_segment([Pos2::new(cc.x + d, cc.y - d), Pos2::new(cc.x - d, cc.y + d)], x_st);
        if close_resp.clicked() {
            self.close_or_hide(ctx);
        }

        ui.add_space(10.0);

        // 3. Completion overlay (Apple Green ✓ / Red ✕ for 2s).
        if let Some((success, detail, expires_at)) = self.send_result_overlay.clone() {
            if std::time::Instant::now() >= expires_at {
                self.send_result_overlay = None;
                self.transfer = None;
                if self.send_mode == SendUiMode::DropPocket {
                    self.close_or_hide(ctx);
                    return;
                }
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(80));
                let (card, _) = ui.allocate_exact_size(Vec2::new(width, 282.0), Sense::hover());
                paint_apple_card(ui, card);
                let center = Pos2::new(card.center().x, card.center().y - 24.0);
                ui.painter()
                    .circle_filled(center, 36.0, if success { GREEN } else { RED });
                let st = Stroke::new(4.2_f32, Color32::WHITE);
                if success {
                    ui.painter().line_segment(
                        [
                            Pos2::new(center.x - 14.0, center.y + 1.0),
                            Pos2::new(center.x - 4.0, center.y + 11.0),
                        ],
                        st,
                    );
                    ui.painter().line_segment(
                        [
                            Pos2::new(center.x - 4.0, center.y + 11.0),
                            Pos2::new(center.x + 15.0, center.y - 10.0),
                        ],
                        st,
                    );
                } else {
                    ui.painter().line_segment(
                        [
                            Pos2::new(center.x - 11.0, center.y - 11.0),
                            Pos2::new(center.x + 11.0, center.y + 11.0),
                        ],
                        st,
                    );
                    ui.painter().line_segment(
                        [
                            Pos2::new(center.x + 11.0, center.y - 11.0),
                            Pos2::new(center.x - 11.0, center.y + 11.0),
                        ],
                        st,
                    );
                }
                ui.painter().text(
                    Pos2::new(center.x, center.y + 56.0),
                    Align2::CENTER_CENTER,
                    if success { "发送成功" } else { "发送失败" },
                    FontId::proportional(17.0),
                    TEXT_PRIMARY,
                );
                let sub = if detail.is_empty() {
                    if success {
                        "文件已送达对方设备".to_string()
                    } else {
                        "请稍后重试".to_string()
                    }
                } else {
                    ellipsize_path(&detail, 64)
                };
                centered_caption(
                    ui,
                    Pos2::new(center.x, center.y + 96.),
                    width - 32.,
                    &sub,
                    12.,
                    TEXT_SECONDARY,
                );
                return;
            }
        }

        // 4. Instant send when files are dropped & exactly 1 device is online!
        if !frame_dropped.is_empty()
            && !self.send_awaiting_result
            && let Some(ref ep) = single_target
        {
            let files_to_send = std::mem::take(&mut frame_dropped);
            if let Some(d) = &self.daemon {
                let ok = d
                    .tx
                    .try_send(DaemonCommand::SendFiles(ep.clone(), files_to_send))
                    .is_ok();
                handle_send_dispatch_result(
                    ok,
                    &mut self.send_awaiting_result,
                    &mut self.send_awaiting_since,
                    &mut self.send_result_overlay,
                    std::time::Instant::now(),
                );
                ctx.request_repaint_after(std::time::Duration::from_millis(80));
            }
        }

        // 4b. Auto-dismiss Drop Pocket if it was opened by a global file drag and the user
        //     released the mouse button without dropping any file into the pocket.
        if self.send_mode == SendUiMode::DropPocket
            && self.send_queue.is_empty()
            && frame_dropped.is_empty()
            && !self.send_awaiting_result
            && self.send_result_overlay.is_none()
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(80));
            let mouse_down = crate::tray::is_left_mouse_down();
            if !mouse_down
                && !hovering_drop
                && self.pocket_opened_at.elapsed() >= std::time::Duration::from_millis(450)
            {
                let released_at = *self
                    .pocket_release_seen_at
                    .get_or_insert_with(std::time::Instant::now);
                if released_at.elapsed() >= std::time::Duration::from_millis(350) {
                    self.close_or_hide(ctx);
                    return;
                }
            } else {
                self.pocket_release_seen_at = None;
            }
        }

        // 5. Focal Drop Card (282pt tall) — either big Drop Pocket or multi-device orb picker.
        let card_h = 282.0_f32;
        if self.send_queue.is_empty() && frame_dropped.is_empty() {
            let (card, resp) = ui.allocate_exact_size(Vec2::new(width, card_h), Sense::click());
            let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            let fill = if hovering_drop {
                Color32::from_rgb(224, 240, 255)
            } else {
                Color32::from_rgb(238, 245, 255)
            };
            let border = if hovering_drop {
                Stroke::new(2.2_f32, BLUE)
            } else {
                Stroke::new(1.2_f32, Color32::from_rgb(198, 222, 255))
            };
            ui.painter()
                .rect_filled(card, CornerRadius::same(18), fill);
            ui.painter()
                .rect_stroke(card, CornerRadius::same(18), border, StrokeKind::Inside);

            // Stylized Folder + Lightning Bolt emblem (Apple clean vector look)
            let fc = Pos2::new(card.center().x, card.top() + 92.0);
            let fw = if hovering_drop { 86.0_f32 } else { 80.0_f32 };
            let fh = if hovering_drop { 62.0_f32 } else { 58.0_f32 };
            let tab = Rect::from_min_size(
                Pos2::new(fc.x - fw * 0.5, fc.y - fh * 0.5 - 9.0),
                Vec2::new(fw * 0.44, 16.0),
            );
            let folder_back = Color32::from_rgb(132, 184, 255);
            let folder_front = if hovering_drop {
                BLUE
            } else {
                Color32::from_rgb(56, 146, 255)
            };
            ui.painter()
                .rect_filled(tab, CornerRadius::same(6), folder_back);
            // Paper sheets peeking out
            let sheet = Rect::from_min_size(
                Pos2::new(fc.x - fw * 0.34, fc.y - fh * 0.5 - 3.0),
                Vec2::new(fw * 0.68, 22.0),
            );
            ui.painter()
                .rect_filled(sheet, CornerRadius::same(5), Color32::WHITE);
            let body = Rect::from_center_size(Pos2::new(fc.x, fc.y + 4.0), Vec2::new(fw, fh));
            ui.painter()
                .rect_filled(body, CornerRadius::same(12), folder_front);
            // White lightning bolt centered inside folder
            let bolt = vec![
                Pos2::new(fc.x + 2.0, fc.y - 11.0),
                Pos2::new(fc.x - 10.0, fc.y + 5.0),
                Pos2::new(fc.x - 1.0, fc.y + 5.0),
                Pos2::new(fc.x - 4.0, fc.y + 19.0),
                Pos2::new(fc.x + 11.0, fc.y + 1.0),
                Pos2::new(fc.x + 2.0, fc.y + 1.0),
            ];
            ui.painter().add(egui::Shape::convex_polygon(
                bolt,
                Color32::WHITE,
                Stroke::NONE,
            ));

            // Bold headline
            let line1 = if hovering_drop {
                "松手立即发送"
            } else {
                "文件拖到这"
            };
            let line2 = if let Some(ref ep) = single_target {
                format!("秒传给 {}", ellipsize_orb_name(&ep.name, 12))
            } else if !active_devices.is_empty() {
                format!("秒传给小米设备（{} 台在线）", active_devices.len())
            } else {
                "秒传给小米设备".to_string()
            };
            ui.painter().text(
                Pos2::new(card.center().x, card.top() + 166.0),
                Align2::CENTER_CENTER,
                line1,
                FontId::proportional(19.0),
                TEXT_PRIMARY,
            );
            ui.painter().text(
                Pos2::new(card.center().x, card.top() + 194.0),
                Align2::CENTER_CENTER,
                line2,
                FontId::proportional(16.5),
                if hovering_drop { BLUE_HOVER } else { TEXT_PRIMARY },
            );

            // Live transfer progress bar or quiet capability subtitle
            if let Some(tr) = &self.transfer
                && !tr.done
                && tr.direction.starts_with("发送")
            {
                let ratio = (tr.transferred as f32 / tr.total.max(1) as f32).clamp(0.0, 1.0);
                let bw = width - 48.0;
                let bar = Rect::from_min_size(
                    Pos2::new(card.center().x - bw * 0.5, card.bottom() - 36.0),
                    Vec2::new(bw, 6.0),
                );
                ui.painter()
                    .rect_filled(bar, CornerRadius::same(3), Color32::WHITE);
                ui.painter().rect_filled(
                    Rect::from_min_size(bar.min, Vec2::new((bw * ratio).max(6.0), 6.0)),
                    CornerRadius::same(3),
                    BLUE,
                );
                ui.painter().text(
                    Pos2::new(card.center().x, card.bottom() - 18.0),
                    Align2::CENTER_CENTER,
                    format!("{} · {}%", tr.status, (ratio * 100.0).round() as i32),
                    FontId::proportional(11.0),
                    BLUE_LINK,
                );
            } else {
                ui.painter().text(
                    Pos2::new(card.center().x, card.bottom() - 28.0),
                    Align2::CENTER_CENTER,
                    if active_devices.is_empty() {
                        "正在搜索局域网小米设备 · 点击可先选文件"
                    } else {
                        "支持大文件与文件夹 · 点击也可选择文件"
                    },
                    FontId::proportional(11.0),
                    TEXT_SECONDARY,
                );
            }

            if resp.clicked() && !self.send_awaiting_result {
                // User explicitly clicked to pick files; keep window open until done.
                self.send_mode = SendUiMode::InApp;
                if let Some(files) = rfd::FileDialog::new().pick_files() {
                    if let Some(ref ep) = single_target
                        && let Some(d) = &self.daemon
                    {
                        let ok = d
                            .tx
                            .try_send(DaemonCommand::SendFiles(ep.clone(), files))
                            .is_ok();
                        handle_send_dispatch_result(
                            ok,
                            &mut self.send_awaiting_result,
                            &mut self.send_awaiting_since,
                            &mut self.send_result_overlay,
                            std::time::Instant::now(),
                        );
                    } else {
                        for f in files {
                            if !self.send_queue.contains(&f) {
                                self.send_queue.push(f);
                            }
                        }
                    }
                }
            }
        } else {
            // Queue has files (multiple devices online or files added before device connected):
            for p in frame_dropped.drain(..) {
                if !self.send_queue.contains(&p) {
                    self.send_queue.push(p);
                }
            }
            let (card, _) = ui.allocate_exact_size(Vec2::new(width, card_h), Sense::hover());
            paint_apple_card(ui, card);

            // Top file summary bar
            let first_name = self
                .send_queue
                .first()
                .and_then(|p| p.file_name())
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "已选文件".into());
            let file_label = if self.send_queue.len() == 1 {
                ellipsize_path(&first_name, 20)
            } else {
                format!("{} 等 {} 项", ellipsize_path(&first_name, 14), self.send_queue.len())
            };
            ui.painter().text(
                Pos2::new(card.left() + 14.0, card.top() + 24.0),
                Align2::LEFT_CENTER,
                file_label,
                FontId::proportional(13.0),
                TEXT_PRIMARY,
            );
            let clr_rect = Rect::from_min_size(
                Pos2::new(card.right() - 56.0, card.top() + 11.0),
                Vec2::new(44.0, 26.0),
            );
            if paint_soft_button(ui, clr_rect, "清空", "pocket_clear").clicked() {
                self.send_queue.clear();
            }
            ui.painter().line_segment(
                [
                    Pos2::new(card.left() + 14.0, card.top() + 46.0),
                    Pos2::new(card.right() - 14.0, card.top() + 46.0),
                ],
                Stroke::new(0.8_f32, DIVIDER),
            );

            ui.painter().text(
                Pos2::new(card.center().x, card.top() + 66.0),
                Align2::CENTER_CENTER,
                "点击下方设备立即发送",
                FontId::proportional(11.5),
                TEXT_SECONDARY,
            );

            // AirDrop device orbs (up to 4 shown cleanly in 2 columns)
            if active_devices.is_empty() {
                ui.painter().text(
                    Pos2::new(card.center().x, card.center().y + 30.0),
                    Align2::CENTER_CENTER,
                    "暂未发现小米设备",
                    FontId::proportional(13.0),
                    TEXT_MUTED,
                );
            } else {
                let shown = active_devices.len().min(4);
                let cols = if shown == 1 { 1 } else { 2 };
                let cell_w = (width - 20.0) / cols as f32;
                let cell_h = 102.0_f32;
                for (i, ep) in active_devices.iter().take(shown).enumerate() {
                    let r_i = i / cols;
                    let c_i = i % cols;
                    let cell = Rect::from_min_size(
                        Pos2::new(
                            card.left() + 10.0 + c_i as f32 * cell_w,
                            card.top() + 80.0 + r_i as f32 * cell_h,
                        ),
                        Vec2::new(cell_w, cell_h),
                    );
                    let oc = Pos2::new(cell.center().x, cell.top() + 34.0);
                    let pointer_on = drop_pointer_pos.is_some_and(|p| cell.contains(p));
                    let resp = ui
                        .interact(cell, ui.id().with(("pocket_orb", i)), Sense::click())
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text(if ep.instance.starts_with("ble-live-") {
                            crate::daemon::BLE_SEND_ERROR.to_owned()
                        } else {
                            format!("发送至 {} ({})", ep.name, ep.ip)
                        });
                    let hi = resp.hovered() || (hovering_drop && pointer_on);
                    ui.painter().circle_filled(
                        oc,
                        28.0,
                        if hi {
                            Color32::from_rgb(224, 240, 255)
                        } else {
                            GREEN_BG
                        },
                    );
                    ui.painter().circle_stroke(
                        oc,
                        28.0,
                        Stroke::new(
                            if hi { 2.0_f32 } else { 1.2_f32 },
                            if hi { BLUE } else { GREEN_BORDER },
                        ),
                    );
                    draw_device_glyph(
                        ui,
                        oc,
                        ep.device_type,
                        if hi { BLUE } else { GREEN_TEXT },
                        1.2,
                    );
                    // Wrapped centered device name (up to 2 full lines so "Xiaomi 15" vs "Xiaomi 15 Pro" are unmistakable).
                    let name_color = if hi { BLUE_HOVER } else { TEXT_PRIMARY };
                    let mut job = egui::text::LayoutJob::simple(
                        ep.name.clone(),
                        FontId::proportional(11.5),
                        name_color,
                        (cell_w - 8.0).max(60.0),
                    );
                    job.halign = Align::Center;
                    job.wrap.max_rows = 2;
                    let galley = ui.fonts(|f| f.layout_job(job));
                    ui.painter().galley(
                        Pos2::new(cell.center().x, oc.y + 34.0),
                        galley,
                        name_color,
                    );
                    if resp.clicked() && !self.send_awaiting_result
                        && let Some(d) = &self.daemon
                    {
                        let ok = d
                            .tx
                            .try_send(DaemonCommand::SendFiles(
                                ep.clone(),
                                self.send_queue.clone(),
                            ))
                            .is_ok();
                        handle_send_dispatch_result(
                            ok,
                            &mut self.send_awaiting_result,
                            &mut self.send_awaiting_since,
                            &mut self.send_result_overlay,
                            std::time::Instant::now(),
                        );
                    }
                }
            }
        }
    }

    fn render_send_files(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, width: f32) {
        // 1. Check 2-second full-window completion overlay (Blue ✓ or Red ✕).
        if let Some((success, detail, expires_at)) = self.send_result_overlay.clone() {
            if std::time::Instant::now() >= expires_at {
                self.send_result_overlay = None;
                self.transfer = None;
                if self.send_mode == SendUiMode::ContextMenu {
                    self.send_mode = SendUiMode::InApp;
                    self.sync_window_height(ctx, self.send_mode.window_height());
                }
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(80));
                let avail_h = (self.last_window_h - 86.0).max(240.0);
                let (box_rect, _) =
                    ui.allocate_exact_size(Vec2::new(width, avail_h), Sense::hover());
                let center = Pos2::new(box_rect.center().x, box_rect.center().y - 22.0);
                let r = 46.0_f32;
                let circle_color = if success { GREEN } else { RED };
                ui.painter().circle_filled(center, r, circle_color);
                let st = Stroke::new(5.5_f32, Color32::WHITE);
                if success {
                    ui.painter().line_segment(
                        [
                            Pos2::new(center.x - 18.0, center.y + 1.0),
                            Pos2::new(center.x - 5.0, center.y + 14.0),
                        ],
                        st,
                    );
                    ui.painter().line_segment(
                        [
                            Pos2::new(center.x - 5.0, center.y + 14.0),
                            Pos2::new(center.x + 20.0, center.y - 13.0),
                        ],
                        st,
                    );
                } else {
                    ui.painter().line_segment(
                        [
                            Pos2::new(center.x - 15.0, center.y - 15.0),
                            Pos2::new(center.x + 15.0, center.y + 15.0),
                        ],
                        st,
                    );
                    ui.painter().line_segment(
                        [
                            Pos2::new(center.x + 15.0, center.y - 15.0),
                            Pos2::new(center.x - 15.0, center.y + 15.0),
                        ],
                        st,
                    );
                }
                ui.painter().text(
                    Pos2::new(center.x, center.y + r + 24.0),
                    Align2::CENTER_CENTER,
                    if success {
                        "发送成功"
                    } else {
                        "发送失败"
                    },
                    FontId::proportional(19.0),
                    TEXT_PRIMARY,
                );
                let sub = if detail.is_empty() {
                    if success {
                        "文件已发送至对方设备".to_string()
                    } else {
                        "请稍后重试或查看解析日志".to_string()
                    }
                } else {
                    ellipsize_path(&detail, 36)
                };
                ui.painter().text(
                    Pos2::new(center.x, center.y + r + 48.0),
                    Align2::CENTER_CENTER,
                    sub,
                    FontId::proportional(12.0),
                    TEXT_MUTED,
                );
                return;
            }
        }

        let is_ctx = self.send_mode == SendUiMode::ContextMenu;
        // Capture dropped files once per frame: if dropped directly on a device orb below,
        // send immediately (AirDrop-style); otherwise add to the send queue.
        let mut frame_dropped: Vec<PathBuf> = if !is_ctx {
            ctx.input(|i| {
                i.raw
                    .dropped_files
                    .iter()
                    .filter_map(|f| f.path.clone())
                    .collect()
            })
        } else {
            Vec::new()
        };
        let hovering_drop = !is_ctx && ctx.input(|i| !i.raw.hovered_files.is_empty());
        let drop_pointer_pos = ctx.input(|i| i.pointer.hover_pos().or(i.pointer.interact_pos()));

        let pad = 14.0_f32;
        let inner_w = width - pad * 2.0;

        // Card 1: compact file-name card (ContextMenu) OR full add/drag queue (InApp)
        if is_ctx {
            let extra_h = if self.send_queue.len() <= MAX_SEND_ITEMS_INLINE {
                0.0
            } else {
                26.0
            };
            if self.send_result_overlay.is_none() {
                let target_h = WIN_H_SEND_CONTEXT + extra_h;
                if self
                    .transfer
                    .as_ref()
                    .is_some_and(|t| !t.done && t.direction.starts_with("发送"))
                {
                    self.sync_window_height(ctx, target_h + 30.0);
                } else {
                    self.sync_window_height(ctx, target_h);
                }
            }
            let card1_h = 62.0 + extra_h;
            let (c1, _) = ui.allocate_exact_size(Vec2::new(width, card1_h), Sense::hover());
            ui.painter()
                .rect_filled(c1, CornerRadius::same(14), CARD_BG);
            ui.painter().rect_stroke(
                c1,
                CornerRadius::same(14),
                Stroke::new(1.0_f32, CARD_BORDER),
                StrokeKind::Inside,
            );
            let total_bytes: u64 = self
                .send_queue
                .iter()
                .filter_map(|p| {
                    std::fs::metadata(p)
                        .ok()
                        .filter(|m| m.is_file())
                        .map(|m| m.len())
                })
                .sum();
            let header = if self.send_queue.len() <= 1 {
                "当前文件".to_string()
            } else {
                format!(
                    "当前所选（{} 项 · {}）",
                    self.send_queue.len(),
                    crate::daemon::format_bytes(total_bytes)
                )
            };
            ui.painter().text(
                Pos2::new(c1.left() + pad, c1.top() + 18.0),
                Align2::LEFT_CENTER,
                header,
                FontId::proportional(11.5),
                TEXT_MUTED,
            );
            let body_y = c1.top() + 31.0;
            let body_h = card1_h - 38.0;
            let body_rect = Rect::from_min_size(
                Pos2::new(c1.left() + pad, body_y),
                Vec2::new(inner_w, body_h),
            );
            if self.send_queue.len() <= 1 {
                let (name, meta) = self
                    .send_queue
                    .first()
                    .map(|p| {
                        let n = p
                            .file_name()
                            .map(|x| x.to_string_lossy().into_owned())
                            .unwrap_or_else(|| p.display().to_string());
                        let m = match std::fs::metadata(p) {
                            Ok(md) if md.is_dir() => "文件夹".to_string(),
                            Ok(md) => crate::daemon::format_bytes(md.len()),
                            Err(_) => String::new(),
                        };
                        (n, m)
                    })
                    .unwrap_or_else(|| ("未选择文件".into(), String::new()));
                ui.painter().text(
                    Pos2::new(body_rect.left(), body_rect.center().y),
                    Align2::LEFT_CENTER,
                    ellipsize_path(&name, 30),
                    FontId::proportional(13.5),
                    TEXT_PRIMARY,
                );
                if !meta.is_empty() {
                    ui.painter().text(
                        Pos2::new(body_rect.right(), body_rect.center().y),
                        Align2::RIGHT_CENTER,
                        meta,
                        FontId::proportional(11.5),
                        TEXT_MUTED,
                    );
                }
            } else {
                let mut list_ui = ui.new_child(egui::UiBuilder::new().max_rect(body_rect));
                egui::ScrollArea::vertical()
                    .id_salt("ctx_send_scroll")
                    .max_height(body_h)
                    .show(&mut list_ui, |ui| {
                        for path in &self.send_queue {
                            let name = path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| path.display().to_string());
                            let meta = match std::fs::metadata(path) {
                                Ok(md) if md.is_dir() => "文件夹".to_string(),
                                Ok(md) => crate::daemon::format_bytes(md.len()),
                                Err(_) => String::new(),
                            };
                            let (rr, _) = ui.allocate_exact_size(
                                Vec2::new(inner_w - 6.0, 21.0),
                                Sense::hover(),
                            );
                            ui.painter().text(
                                Pos2::new(rr.left(), rr.center().y),
                                Align2::LEFT_CENTER,
                                ellipsize_path(&name, 30),
                                FontId::proportional(12.5),
                                TEXT_PRIMARY,
                            );
                            if !meta.is_empty() {
                                ui.painter().text(
                                    Pos2::new(rr.right(), rr.center().y),
                                    Align2::RIGHT_CENTER,
                                    meta,
                                    FontId::proportional(11.0),
                                    TEXT_MUTED,
                                );
                            }
                        }
                    });
            }
        } else {
            let card1_h = 154.0_f32;
            let (c1, _) = ui.allocate_exact_size(Vec2::new(width, card1_h), Sense::hover());
            ui.painter().rect_filled(
                c1,
                CornerRadius::same(16),
                if hovering_drop {
                    Color32::from_rgb(239, 246, 255)
                } else {
                    CARD_BG
                },
            );
            ui.painter().rect_stroke(
                c1,
                CornerRadius::same(16),
                Stroke::new(
                    if hovering_drop { 1.6_f32 } else { 1.0_f32 },
                    if hovering_drop { BLUE } else { CARD_BORDER },
                ),
                StrokeKind::Inside,
            );

            let total_bytes: u64 = self
                .send_queue
                .iter()
                .filter_map(|p| {
                    std::fs::metadata(p)
                        .ok()
                        .filter(|m| m.is_file())
                        .map(|m| m.len())
                })
                .sum();
            let queue_title = if self.send_queue.is_empty() {
                "待发送文件".to_string()
            } else if total_bytes > 0 {
                format!(
                    "待发送文件（{} 项 · {}）",
                    self.send_queue.len(),
                    crate::daemon::format_bytes(total_bytes)
                )
            } else {
                format!("待发送文件（{} 项）", self.send_queue.len())
            };
            ui.painter().text(
                Pos2::new(c1.left() + pad, c1.top() + 20.0),
                Align2::LEFT_CENTER,
                queue_title,
                FontId::proportional(13.0),
                TEXT_PRIMARY,
            );

            let clear_rect = Rect::from_min_size(
                Pos2::new(c1.right() - pad - 42.0, c1.top() + 8.0),
                Vec2::new(42.0, 24.0),
            );
            if !self.send_queue.is_empty() {
                let cr = ui
                    .interact(clear_rect, ui.id().with("send_clear"), Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                ui.painter().text(
                    Pos2::new(clear_rect.right(), clear_rect.center().y),
                    Align2::RIGHT_CENTER,
                    "清空",
                    FontId::proportional(12.0),
                    if cr.hovered() { RED } else { TEXT_MUTED },
                );
                if cr.clicked() {
                    self.send_queue.clear();
                }
            }

            let list_rect = Rect::from_min_size(
                Pos2::new(c1.left() + pad, c1.top() + 36.0),
                Vec2::new(inner_w, 72.0),
            );
            if self.send_queue.is_empty() {
                ui.painter()
                    .rect_filled(list_rect, CornerRadius::same(10), Color32::WHITE);
                ui.painter().rect_stroke(
                    list_rect,
                    CornerRadius::same(10),
                    Stroke::new(1.0_f32, CARD_BORDER),
                    StrokeKind::Inside,
                );
                ui.painter().text(
                    list_rect.center(),
                    Align2::CENTER_CENTER,
                    "拖拽文件/文件夹到这里，或点击下方按钮添加",
                    FontId::proportional(12.0),
                    TEXT_MUTED,
                );
            } else {
                let mut list_ui = ui.new_child(egui::UiBuilder::new().max_rect(list_rect));
                let mut remove_idx: Option<usize> = None;
                egui::ScrollArea::vertical()
                    .id_salt("send_queue_scroll")
                    .max_height(72.0)
                    .show(&mut list_ui, |ui| {
                        for (idx, path) in self.send_queue.iter().enumerate() {
                            let name = path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| path.display().to_string());
                            let meta_tag = match std::fs::metadata(path) {
                                Ok(m) if m.is_dir() => "文件夹".to_string(),
                                Ok(m) => crate::daemon::format_bytes(m.len()),
                                Err(_) => "预览".to_string(),
                            };
                            let (rr, _) = ui.allocate_exact_size(
                                Vec2::new(inner_w - 6.0, 22.0),
                                Sense::hover(),
                            );
                            ui.painter().text(
                                Pos2::new(rr.left() + 2.0, rr.center().y),
                                Align2::LEFT_CENTER,
                                ellipsize_path(&name, 30),
                                FontId::proportional(12.0),
                                TEXT_PRIMARY,
                            );
                            ui.painter().text(
                                Pos2::new(rr.right() - 22.0, rr.center().y),
                                Align2::RIGHT_CENTER,
                                meta_tag,
                                FontId::proportional(11.0),
                                TEXT_MUTED,
                            );
                            let x_rect = Rect::from_min_size(
                                Pos2::new(rr.right() - 18.0, rr.center().y - 9.0),
                                Vec2::splat(18.0),
                            );
                            let xr = ui
                                .interact(x_rect, ui.id().with(("rm_q", idx)), Sense::click())
                                .on_hover_cursor(egui::CursorIcon::PointingHand);
                            ui.painter().text(
                                x_rect.center(),
                                Align2::CENTER_CENTER,
                                "×",
                                FontId::proportional(13.0),
                                if xr.hovered() { RED } else { TEXT_MUTED },
                            );
                            if xr.clicked() {
                                remove_idx = Some(idx);
                            }
                        }
                    });
                if let Some(i) = remove_idx {
                    self.send_queue.remove(i);
                }
            }

            let btn_w = (inner_w - 8.0) * 0.5;
            let add_f_rect = Rect::from_min_size(
                Pos2::new(c1.left() + pad, c1.top() + 115.0),
                Vec2::new(btn_w, 28.0),
            );
            if paint_soft_button(ui, add_f_rect, "添加文件...", "btn_add_files").clicked()
                && let Some(files) = rfd::FileDialog::new().pick_files()
            {
                for p in files {
                    if !self.send_queue.contains(&p) {
                        self.send_queue.push(p);
                    }
                }
            }
            let add_d_rect = Rect::from_min_size(
                Pos2::new(add_f_rect.right() + 8.0, c1.top() + 115.0),
                Vec2::new(btn_w, 28.0),
            );
            if paint_soft_button(ui, add_d_rect, "添加文件夹...", "btn_add_folder").clicked()
                && let Some(dir) = rfd::FileDialog::new().pick_folder()
                && !self.send_queue.contains(&dir)
            {
                self.send_queue.push(dir);
            }
        }

        ui.add_space(10.0);

        // Card 2: Circular Device Orbs (click orb directly to send!)
        let card2_h = if is_ctx { 216.0_f32 } else { 196.0_f32 };
        let (c2, _) = ui.allocate_exact_size(Vec2::new(width, card2_h), Sense::hover());
        ui.painter()
            .rect_filled(c2, CornerRadius::same(16), CARD_BG);
        ui.painter().rect_stroke(
            c2,
            CornerRadius::same(16),
            Stroke::new(1.0_f32, CARD_BORDER),
            StrokeKind::Inside,
        );
        ui.painter().text(
            Pos2::new(c2.left() + pad, c2.top() + 20.0),
            Align2::LEFT_CENTER,
            if self.devices.is_empty() {
                "附近小米设备".to_string()
            } else {
                format!("点击设备发送（在线 {} 台）", self.devices.len())
            },
            FontId::proportional(13.0),
            TEXT_PRIMARY,
        );
        let refresh_rect = Rect::from_min_size(
            Pos2::new(c2.right() - pad - 56.0, c2.top() + 8.0),
            Vec2::new(56.0, 24.0),
        );
        let rf = ui
            .interact(
                refresh_rect,
                ui.id().with("send_refresh_dev"),
                Sense::click(),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        ui.painter().text(
            Pos2::new(refresh_rect.right(), refresh_rect.center().y),
            Align2::RIGHT_CENTER,
            "刷新扫描",
            FontId::proportional(12.0),
            if rf.hovered() { BLUE_HOVER } else { BLUE_LINK },
        );
        if rf.clicked()
            && let Some(d) = &self.daemon
        {
            let _ = d.tx.try_send(DaemonCommand::RefreshDevices);
        }

        let orb_area = Rect::from_min_size(
            Pos2::new(c2.left() + pad, c2.top() + 40.0),
            Vec2::new(inner_w, card2_h - 52.0),
        );
        if self.devices.is_empty() {
            ui.painter().text(
                orb_area.center(),
                Align2::CENTER_CENTER,
                "暂未发现小米设备\n请确认手机/平板同一局域网并已开启互传",
                FontId::proportional(12.0),
                TEXT_MUTED,
            );
        } else {
            let devices = self.devices.clone();
            let can_send = !self.send_queue.is_empty() && !self.send_awaiting_result;
            let cols = 3usize.min(devices.len()).max(1);
            let scroll_inner_w = if devices.len() > 3 {
                inner_w - 10.0
            } else {
                inner_w
            };
            let cell_w = (scroll_inner_w / cols as f32).min(126.0);
            let row_h = 104.0_f32;
            let rows = devices.len().div_ceil(cols);
            let grid_h = rows as f32 * row_h;
            let top_pad = if rows == 1 {
                ((orb_area.height() - grid_h) * 0.5).max(4.0)
            } else {
                4.0
            };
            let content_h = top_pad + grid_h + 4.0;
            let mut orb_ui = ui.new_child(egui::UiBuilder::new().max_rect(orb_area));
            egui::ScrollArea::vertical()
                .id_salt("send_orb_scroll")
                .max_height(orb_area.height())
                .show(&mut orb_ui, |ui| {
                    let (grid_rect, _) = ui
                        .allocate_exact_size(Vec2::new(scroll_inner_w, content_h), Sense::hover());
                    for (r_idx, chunk) in devices.chunks(cols).enumerate() {
                        let y = grid_rect.top() + top_pad + r_idx as f32 * row_h;
                        let total_row_w = chunk.len() as f32 * cell_w;
                        let start_x = grid_rect.center().x - total_row_w * 0.5;
                        for (c_idx, ep) in chunk.iter().enumerate() {
                            let idx = r_idx * cols + c_idx;
                            let is_conn = self.connected_peers.contains(&(ep.ip, ep.port));
                            let cell_rect = Rect::from_min_size(
                                Pos2::new(start_x + c_idx as f32 * cell_w, y),
                                Vec2::new(cell_w, row_h),
                            );
                            let orb_center =
                                Pos2::new(cell_rect.center().x, cell_rect.top() + 38.0);
                            let pointer_on_orb = drop_pointer_pos
                                .is_some_and(|p| cell_rect.expand(4.0).contains(p));
                            let drop_hovered = hovering_drop && pointer_on_orb && !self.send_awaiting_result;
                            let dropped_here =
                                !frame_dropped.is_empty() && pointer_on_orb && !self.send_awaiting_result;
                            let orb_r = if drop_hovered { 34.5_f32 } else { 31.0_f32 };
                            let resp = ui
                                .interact(
                                    cell_rect,
                                    ui.id().with(("send_orb", idx)),
                                    Sense::click(),
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text(
                                    if is_conn && ep.instance.starts_with("ble-live-") {
                                        crate::daemon::BLE_SEND_ERROR.to_owned()
                                    } else if drop_hovered {
                                        format!("松开立即发送至 {}", ep.name)
                                    } else if can_send {
                                        format!("点击发送至 {} ({})", ep.name, ep.ip)
                                    } else if self.send_awaiting_result {
                                        "正在等待当前发送完成…".into()
                                    } else {
                                        format!("拖入文件到此图标即可发送至 {}", ep.name)
                                    },
                                );

                            let active_highlight = drop_hovered || (resp.hovered() && can_send);
                            if drop_hovered {
                                // AirDrop-style Apple Blue halo ring while dragging a file over this device.
                                ui.painter().circle_filled(
                                    orb_center,
                                    orb_r + 6.5,
                                    Color32::from_rgba_unmultiplied(0, 122, 255, 34),
                                );
                            }
                            let bg = if active_highlight {
                                Color32::from_rgb(224, 240, 255)
                            } else if is_conn {
                                GREEN_BG
                            } else {
                                Color32::WHITE
                            };
                            let border = if active_highlight {
                                Stroke::new(2.2_f32, BLUE)
                            } else if is_conn {
                                Stroke::new(1.5_f32, GREEN_BORDER)
                            } else {
                                Stroke::new(1.0_f32, CARD_BORDER)
                            };
                            ui.painter().circle_filled(orb_center, orb_r, bg);
                            ui.painter().circle_stroke(orb_center, orb_r, border);

                            let icon_fg = if active_highlight {
                                BLUE
                            } else if is_conn {
                                GREEN_TEXT
                            } else {
                                TEXT_SECONDARY
                            };
                            draw_device_glyph(ui, orb_center, ep.device_type, icon_fg, 1.35);

                            // Subtle online dot on bottom-right edge of the orb
                            let dot_pos = Pos2::new(orb_center.x + 21.0, orb_center.y + 21.0);
                            ui.painter().circle_filled(dot_pos, 6.5, CARD_BG);
                            ui.painter().circle_filled(
                                dot_pos,
                                4.5,
                                if is_conn {
                                    GREEN
                                } else {
                                    Color32::from_rgb(148, 163, 184)
                                },
                            );

                            // Clean centered device label below orb
                            ui.painter().text(
                                Pos2::new(cell_rect.center().x, orb_center.y + 31.0 + 16.0),
                                Align2::CENTER_CENTER,
                                if drop_hovered {
                                    "松开即发".to_string()
                                } else {
                                    ellipsize_orb_name(&ep.name, 11)
                                },
                                FontId::proportional(12.0),
                                if active_highlight {
                                    BLUE_HOVER
                                } else {
                                    TEXT_PRIMARY
                                },
                            );
                            if dropped_here {
                                let files_to_send = std::mem::take(&mut frame_dropped);
                                if let Some(d) = &self.daemon {
                                    let ok = d
                                        .tx
                                        .try_send(DaemonCommand::SendFiles(
                                            ep.clone(),
                                            files_to_send,
                                        ))
                                        .is_ok();
                                    handle_send_dispatch_result(
                                        ok,
                                        &mut self.send_awaiting_result,
                                        &mut self.send_awaiting_since,
                                        &mut self.send_result_overlay,
                                        std::time::Instant::now(),
                                    );
                                    if !ok {
                                        ctx.request_repaint_after(
                                            std::time::Duration::from_millis(80),
                                        );
                                    }
                                } else if self.preview_mode {
                                    self.send_awaiting_result = false;
                                    self.send_result_overlay = Some((
                                        true,
                                        format!("发送 → {}", ep.name),
                                        std::time::Instant::now()
                                            + std::time::Duration::from_secs(2),
                                    ));
                                    ctx.request_repaint_after(std::time::Duration::from_millis(80));
                                }
                            } else if resp.clicked() && can_send {
                                if let Some(d) = &self.daemon {
                                    let ok =
                                        d.tx.try_send(DaemonCommand::SendFiles(
                                            ep.clone(),
                                            self.send_queue.clone(),
                                        ))
                                        .is_ok();
                                    handle_send_dispatch_result(
                                        ok,
                                        &mut self.send_awaiting_result,
                                        &mut self.send_awaiting_since,
                                        &mut self.send_result_overlay,
                                        std::time::Instant::now(),
                                    );
                                    if !ok {
                                        ctx.request_repaint_after(
                                            std::time::Duration::from_millis(80),
                                        );
                                    }
                                } else if self.preview_mode {
                                    self.send_awaiting_result = false;
                                    self.send_result_overlay = Some((
                                        true,
                                        format!("发送 → {}", ep.name),
                                        std::time::Instant::now()
                                            + std::time::Duration::from_secs(2),
                                    ));
                                    self.send_queue.clear();
                                    ctx.request_repaint_after(std::time::Duration::from_millis(80));
                                }
                            }
                        }
                    }
                });
        }

        // Any files dropped outside a specific device orb are queued cleanly.
        for p in frame_dropped {
            if !self.send_queue.contains(&p) {
                self.send_queue.push(p);
            }
        }

        // Inline subtle progress bar only while an active send is in flight.
        if let Some(tr) = &self.transfer
            && !tr.done
            && tr.direction.starts_with("发送")
        {
            ui.add_space(6.0);
            let ratio = (tr.transferred as f32 / tr.total.max(1) as f32).clamp(0.0, 1.0);
            let (pr, _) = ui.allocate_exact_size(Vec2::new(width, 24.0), Sense::hover());
            let bar =
                Rect::from_min_size(Pos2::new(pr.left(), pr.top() + 16.0), Vec2::new(width, 6.0));
            ui.painter()
                .rect_filled(bar, CornerRadius::same(3), STEP_TRACK_BG);
            if ratio > 0.01 {
                ui.painter().rect_filled(
                    Rect::from_min_size(bar.min, Vec2::new((width * ratio).max(6.0), 6.0)),
                    CornerRadius::same(3),
                    BLUE,
                );
            }
            ui.painter().text(
                Pos2::new(pr.center().x, pr.top() + 6.0),
                Align2::CENTER_CENTER,
                format!("{} · {}%", tr.status, (ratio * 100.0).round() as i32),
                FontId::proportional(10.5),
                TEXT_SECONDARY,
            );
        }

        if !is_ctx {
            if self.send_result_overlay.is_none() {
                if self
                    .transfer
                    .as_ref()
                    .is_some_and(|t| !t.done && t.direction.starts_with("发送"))
                {
                    self.sync_window_height(ctx, WIN_H_SEND + 30.0);
                } else {
                    self.sync_window_height(ctx, WIN_H_SEND);
                }
            }
            ui.add_space(10.0);
            if let Some(idx) = centered_link_bar(ui, width, &["功能与设置", "解析日志"]) {
                match idx {
                    0 => {
                        if self.daemon.as_ref().is_some_and(|d| d.is_remote_ipc) {
                            crate::ipc::spawn_settings_window();
                        } else {
                            self.navigate(ctx, Screen::Settings, true);
                        }
                    }
                    1 => {
                        self.start_diagnostics(ctx);
                        self.show_diagnostics_modal = true;
                    }
                    _ => {}
                }
            }
        }

        // Subtle footnote at very bottom.
        ui.add_space(6.0);
        ui.allocate_ui_with_layout(
            Vec2::new(width, 16.0),
            Layout::top_down(Align::Center),
            |ui| {
                ui.label(
                    RichText::new(if cfg!(target_os = "macos") {
                        "窗口已置顶 · 将文件直接拖到设备图标上松开即发"
                    } else {
                        "物理网卡直连已开启 · 拖到设备图标即发或点击发送"
                    })
                    .size(10.5)
                    .color(TEXT_MUTED),
                );
            },
        );
    }

    fn render_modals(&mut self, ctx: &egui::Context) {
        if self.show_devices_modal || self.show_logs_modal || self.show_diagnostics_modal {
            egui::Area::new(egui::Id::new("modal_scrim"))
                .fixed_pos(Pos2::ZERO)
                .order(egui::Order::Middle)
                .interactable(true)
                .show(ctx, |ui| {
                    let rect = ctx.screen_rect();
                    ui.allocate_exact_size(rect.size(), Sense::click());
                    ui.painter().rect_filled(
                        rect,
                        CornerRadius::same(14),
                        Color32::from_rgba_unmultiplied(15, 23, 42, 42),
                    );
                });
        }
        if self.show_devices_modal {
            let mut open = true;
            egui::Window::new("局域网设备")
                .open(&mut open)
                .order(egui::Order::Foreground)
                .collapsible(false)
                .resizable(false)
                .fixed_size(Vec2::new(372.0, 260.0))
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(&self.session_status)
                                .size(12.0)
                                .color(TEXT_MUTED),
                        );
                        if soft_button(ui, "刷新扫描", Vec2::new(76.0, 26.0)).clicked()
                            && let Some(d) = &self.daemon
                        {
                            let _ = d.tx.try_send(DaemonCommand::RefreshDevices);
                        }
                    });
                    ui.separator();
                    if self.devices.is_empty() {
                        ui.label(
                            RichText::new(
                                "暂未发现设备，请确保与手机/平板同一局域网并登录同一小米账号。",
                            )
                            .size(12.0)
                            .color(TEXT_MUTED),
                        );
                    } else {
                        for ep in self.devices.clone() {
                            let is_conn = self.connected_peers.contains(&(ep.ip, ep.port));
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "● {} ({})",
                                        ep.name,
                                        if is_conn { "已连接" } else { "已发现" }
                                    ))
                                    .size(12.5)
                                    .color(if is_conn {
                                        GREEN_TEXT
                                    } else {
                                        TEXT_PRIMARY
                                    }),
                                );
                                if soft_button(ui, "连接", Vec2::new(48.0, 24.0)).clicked()
                                    && let Some(d) = &self.daemon
                                {
                                    let _ = d.tx.try_send(DaemonCommand::ConnectDevice(ep.clone()));
                                }
                                if soft_button(ui, "发送文件", Vec2::new(66.0, 24.0)).clicked()
                                {
                                    self.show_devices_modal = false;
                                    self.send_mode = SendUiMode::InApp;
                                    self.navigate(ctx, Screen::SendFiles, true);
                                }
                            });
                        }
                    }
                    if let Some(tr) = &self.transfer {
                        ui.separator();
                        let ratio =
                            (tr.transferred as f32 / tr.total.max(1) as f32).clamp(0.0, 1.0);
                        ui.label(
                            RichText::new(format!("{} · {}", tr.status, tr.filename))
                                .size(12.0)
                                .color(if tr.failed { RED } else { TEXT_PRIMARY }),
                        );
                        ui.add(egui::ProgressBar::new(ratio).fill(if tr.failed {
                            RED
                        } else {
                            BLUE
                        }));
                        if tr.failed
                            && soft_button(ui, "解析日志定位原因", Vec2::new(124.0, 26.0)).clicked()
                        {
                            self.show_devices_modal = false;
                            self.start_diagnostics(ctx);
                            self.show_diagnostics_modal = true;
                        }
                    }
                });
            if !open {
                self.show_devices_modal = false;
            }
        }
        if self.show_logs_modal {
            let mut open = true;
            egui::Window::new("运行日志")
                .open(&mut open)
                .order(egui::Order::Foreground)
                .collapsible(false)
                .resizable(false)
                .fixed_size(Vec2::new(388.0, 290.0))
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(206.0)
                        .show(ui, |ui| {
                            for line in self.logs.iter().rev() {
                                ui.label(RichText::new(line).size(11.5).color(TEXT_SECONDARY));
                            }
                        });
                    ui.separator();
                    ui.horizontal(|ui| {
                        if soft_button(ui, "解析日志", Vec2::new(84.0, 26.0)).clicked() {
                            self.show_logs_modal = false;
                            self.start_diagnostics(ctx);
                            self.show_diagnostics_modal = true;
                        }
                        if ui.link("打开日志目录").clicked() {
                            let _ = std::fs::create_dir_all(paths::logs_dir());
                            let _ = open::that(paths::logs_dir());
                        }
                    });
                });
            if !open {
                self.show_logs_modal = false;
            }
        }
        if self.show_diagnostics_modal {
            let mut open = true;
            egui::Window::new("日志诊断与反馈")
                .open(&mut open)
                .order(egui::Order::Foreground)
                .collapsible(false)
                .resizable(false)
                .fixed_size(Vec2::new(408.0, 440.0))
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    let mut reanalyze = false;
                    let mut copy_md: Option<String> = None;
                    if self.diag_report.is_none() {
                        ui.add_space(120.0);
                        ui.vertical_centered(|ui| {
                            if self.diag_rx.is_some() {
                                ui.add(egui::Spinner::new().size(24.0).color(BLUE));
                                ui.add_space(10.0);
                                ui.label(
                                    RichText::new("正在后台分析日志与网络环境，请稍候…")
                                        .size(12.5)
                                        .color(TEXT_SECONDARY),
                                );
                            } else {
                                let msg = if self.diag_timed_out {
                                    "日志诊断超时（15 秒），请点击重试。"
                                } else {
                                    "未能生成诊断报告，请重试。"
                                };
                                ui.label(RichText::new(msg).size(12.5).color(TEXT_SECONDARY));
                                ui.add_space(10.0);
                                if soft_button(ui, "重新解析", Vec2::new(88.0, 28.0)).clicked() {
                                    reanalyze = true;
                                }
                            }
                        });
                    }
                    if let Some(report) = &self.diag_report {
                        let (badge_bg, badge_fg) = match report.overall {
                            Severity::Ok => (GREEN_BG, GREEN_TEXT),
                            Severity::Warn => (Color32::from_rgb(254, 243, 199), AMBER),
                            Severity::Error => (Color32::from_rgb(254, 226, 226), RED),
                        };
                        ui.horizontal(|ui| {
                            Frame::new()
                                .fill(badge_bg)
                                .corner_radius(CornerRadius::same(10))
                                .inner_margin(Margin::symmetric(10, 4))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(report.overall_label())
                                            .size(12.0)
                                            .strong()
                                            .color(badge_fg),
                                    );
                                });
                            ui.label(
                                RichText::new(format!(
                                    "扫描 {} 行 · {} KB",
                                    report.stats.lines_scanned,
                                    report.log_size_bytes / 1024
                                ))
                                .size(11.5)
                                .color(TEXT_MUTED),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if soft_button(ui, "重新解析", Vec2::new(72.0, 26.0)).clicked() {
                                    reanalyze = true;
                                }
                            });
                        });
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(format!(
                                "发现设备 {} · 建连 {} · 成功 {} · 失败 {} · 36018: {} · 超时 {}",
                                report.stats.discovered_events,
                                report.stats.sessions_connected,
                                report.stats.transfers_completed,
                                report.stats.transfers_failed,
                                report.stats.code_36018_count,
                                report.stats.tcp_timeout_count,
                            ))
                            .size(11.0)
                            .color(TEXT_SECONDARY),
                        );
                        ui.separator();
                        egui::ScrollArea::vertical().max_height(266.0).show(ui, |ui| {
                            if report.issues.is_empty() {
                                Frame::new()
                                    .fill(GREEN_BG)
                                    .stroke(Stroke::new(1.0_f32, GREEN_BORDER))
                                    .corner_radius(CornerRadius::same(12))
                                    .inner_margin(Margin::same(12))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.label(
                                            RichText::new("近期日志未检测到典型传输错误。")
                                                .size(12.5)
                                                .strong()
                                                .color(GREEN_TEXT),
                                        );
                                        ui.label(
                                            RichText::new("如刚刚传输失败，请先复现一次后点击右上角「重新解析」。")
                                                .size(11.5)
                                                .color(TEXT_SECONDARY),
                                        );
                                    });
                            } else {
                                for issue in &report.issues {
                                    let (bg, border, title_fg) = match issue.severity {
                                        Severity::Error => (
                                            Color32::from_rgb(254, 242, 242),
                                            Color32::from_rgb(254, 202, 202),
                                            RED,
                                        ),
                                        Severity::Warn => (
                                            Color32::from_rgb(255, 251, 235),
                                            Color32::from_rgb(253, 230, 138),
                                            AMBER,
                                        ),
                                        Severity::Ok => (GREEN_BG, GREEN_BORDER, GREEN_TEXT),
                                    };
                                    Frame::new()
                                        .fill(bg)
                                        .stroke(Stroke::new(1.0_f32, border))
                                        .corner_radius(CornerRadius::same(12))
                                        .inner_margin(Margin::same(10))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.label(
                                                RichText::new(format!(
                                                    "{}（{}次）",
                                                    issue.title, issue.count
                                                ))
                                                .size(12.0)
                                                .strong()
                                                .color(title_fg),
                                            );
                                            if !issue.evidence.is_empty() {
                                                ui.label(
                                                    RichText::new(diagnostics::redact_sensitive(&issue.evidence))
                                                        .size(10.5)
                                                        .color(TEXT_MUTED),
                                                );
                                            }
                                            ui.add_space(2.0);
                                            ui.label(
                                                RichText::new(format!("原因：{}", issue.cause))
                                                    .size(11.0)
                                                    .color(TEXT_PRIMARY),
                                            );
                                            ui.label(
                                                RichText::new(format!("建议：{}", issue.suggestion))
                                                    .size(11.0)
                                                    .color(TEXT_SECONDARY),
                                            );
                                        });
                                    ui.add_space(6.0);
                                }
                            }
                            if !report.env_notes.is_empty() {
                                ui.add_space(2.0);
                                Frame::new()
                                    .fill(CARD_BG)
                                    .stroke(Stroke::new(1.0_f32, CARD_BORDER))
                                    .corner_radius(CornerRadius::same(10))
                                    .inner_margin(Margin::same(9))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.label(
                                            RichText::new("环境检查").size(11.5).strong().color(TEXT_PRIMARY),
                                        );
                                        for note in &report.env_notes {
                                            ui.label(
                                                RichText::new(format!("• {}", diagnostics::redact_sensitive(note)))
                                                    .size(11.0)
                                                    .color(TEXT_SECONDARY),
                                            );
                                        }
                                    });
                            }
                        });
                        ui.separator();
                        ui.horizontal(|ui| {
                            let label = if self.diag_copied {
                                "已复制报告"
                            } else {
                                "复制反馈报告"
                            };
                            if soft_button(ui, label, Vec2::new(108.0, 28.0)).clicked() {
                                copy_md = Some(report.to_feedback_markdown());
                            }
                            if soft_button(ui, "打开日志目录", Vec2::new(96.0, 28.0)).clicked() {
                                let _ = std::fs::create_dir_all(paths::logs_dir());
                                let _ = open::that(paths::logs_dir());
                            }
                            if ui.link("邮件反馈").clicked() {
                                let _ = open::that(format!(
                                    "mailto:lizijin542@gmail.com?subject=MiHyperConnect%20v{}%20Feedback",
                                    env!("CARGO_PKG_VERSION")
                                ));
                            }
                        });
                    }
                    if reanalyze {
                        self.start_diagnostics(ctx);
                    }
                    if let Some(md) = copy_md {
                        ctx.copy_text(md);
                        self.diag_copied = true;
                    }
                });
            if !open {
                self.show_diagnostics_modal = false;
            }
        }
    }

    fn push_log(&mut self, line: String) {
        self.logs.push_back(line);
        while self.logs.len() > 120 {
            self.logs.pop_front();
        }
    }

    fn start_update_check(&mut self, ctx: &egui::Context, manual: bool) {
        if self.update_checking {
            if manual {
                self.update_check_manual = true;
            }
            return;
        }
        self.update_checking = true;
        self.update_check_manual = manual;
        if manual {
            self.update_status_banner = None;
            // Pick up any download-source change saved from the standalone Update window.
            self.config.update_source = AppConfig::load().update_source;
        }
        let source = self.config.update_source;
        let current = env!("CARGO_PKG_VERSION").to_owned();
        let (tx, rx) = std::sync::mpsc::channel();
        self.update_check_rx = Some(rx);
        let ctx_wake = ctx.clone();
        if std::thread::Builder::new()
            .name("mi-update-check".into())
            .spawn(move || {
                let res = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt
                        .block_on(updater::check_for_updates(&current, source))
                        .map_err(|e| format!("{e:#}")),
                    Err(e) => Err(format!("创建异步运行时失败：{e}")),
                };
                let _ = tx.send(res);
                ctx_wake.request_repaint();
            })
            .is_err()
        {
            self.update_checking = false;
            self.update_check_rx = None;
            if manual {
                self.update_status_banner = Some((
                    "检查失败，点击重试".into(),
                    AMBER,
                    std::time::Instant::now() + UPDATE_ERROR_BANNER_DURATION,
                ));
            }
        }
    }

    fn poll_updates(&mut self, ctx: &egui::Context) {
        if let Some((_, _, expires_at)) = &self.update_status_banner {
            let now = std::time::Instant::now();
            if now >= *expires_at {
                self.update_status_banner = None;
            } else {
                ctx.request_repaint_after(expires_at.saturating_duration_since(now));
            }
        }

        if let Some(rx) = self.update_check_rx.as_ref() {
            match rx.try_recv() {
                Ok(res) => {
                    self.update_checking = false;
                    self.update_check_rx = None;
                    let manual = self.update_check_manual;
                    self.update_check_manual = false;
                    match res {
                        Ok(CheckOutcome::UpdateAvailable(info)) => {
                            self.push_log(format!(
                                "发现新版本 {}（当前 v{}）",
                                info.tag,
                                env!("CARGO_PKG_VERSION")
                            ));
                            self.update_status_banner = None;
                            if manual && let Err(err) = spawn_update_window_process(&info) {
                                self.push_log(format!("打开更新窗口失败：{err:#}"));
                                self.update_status_banner = Some((
                                    "打开更新窗口失败".into(),
                                    AMBER,
                                    std::time::Instant::now() + UPDATE_ERROR_BANNER_DURATION,
                                ));
                                ctx.request_repaint_after(UPDATE_ERROR_BANNER_DURATION);
                            }
                            self.update_available = Some(info);
                        }
                        Ok(CheckOutcome::UpToDate { .. }) => {
                            self.update_available = None;
                            if manual {
                                self.update_status_banner = Some((
                                    "已是最新版本".into(),
                                    GREEN_TEXT,
                                    std::time::Instant::now() + UPDATE_UP_TO_DATE_DURATION,
                                ));
                                ctx.request_repaint_after(UPDATE_UP_TO_DATE_DURATION);
                            }
                        }
                        Err(err) => {
                            self.push_log(format!("检查更新失败：{err}"));
                            if manual {
                                self.update_status_banner = Some((
                                    "检查失败，点击重试".into(),
                                    AMBER,
                                    std::time::Instant::now() + UPDATE_ERROR_BANNER_DURATION,
                                ));
                                ctx.request_repaint_after(UPDATE_ERROR_BANNER_DURATION);
                            }
                        }
                    }
                    ctx.request_repaint();
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(120));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.update_checking = false;
                    self.update_check_rx = None;
                    if self.update_check_manual {
                        self.update_status_banner = Some((
                            "检查失败，点击重试".into(),
                            AMBER,
                            std::time::Instant::now() + UPDATE_ERROR_BANNER_DURATION,
                        ));
                    }
                    self.update_check_manual = false;
                }
            }
        }
    }

    fn render_check_update_footer(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, width: f32) {
        let (label, color, can_click, opens_existing) = if self.update_checking {
            ("正在检查更新…".to_owned(), TEXT_MUTED, false, false)
        } else if let Some((ref text, col, _)) = self.update_status_banner {
            (text.clone(), col, text != "已是最新版本", false)
        } else if let Some(ref info) = self.update_available {
            (
                format!("发现新版本 {} · 点击更新", info.tag),
                BLUE_LINK,
                true,
                true,
            )
        } else {
            ("检查更新".to_owned(), TEXT_MUTED, true, false)
        };

        let (row, _) = ui.allocate_exact_size(Vec2::new(width, 18.0), Sense::hover());
        let font = FontId::proportional(11.5);
        let text_w = ui
            .painter()
            .layout_no_wrap(label.clone(), font.clone(), color)
            .size()
            .x
            + 16.0;
        let hit = Rect::from_center_size(row.center(), Vec2::new(text_w.min(width), 18.0));
        let sense = if can_click {
            Sense::click()
        } else {
            Sense::hover()
        };
        let resp = ui.interact(hit, ui.id().with("footer_check_update"), sense);
        let resp = if can_click {
            resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        } else {
            resp
        };
        let fg = if resp.hovered() && can_click {
            BLUE_HOVER
        } else {
            color
        };
        ui.painter()
            .text(hit.center(), Align2::CENTER_CENTER, label, font, fg);
        if resp.clicked() && can_click {
            if opens_existing && let Some(ref info) = self.update_available {
                let info_clone = info.clone();
                if let Err(err) = spawn_update_window_process(&info_clone) {
                    self.push_log(format!("打开更新窗口失败：{err:#}"));
                }
            } else {
                self.start_update_check(ctx, true);
            }
        }
    }
}

fn spawn_update_window_process(info: &ReleaseInfo) -> anyhow::Result<()> {
    let dir = paths::try_data_dir()?;
    mi_core::common::ensure_private_dir_sync(&dir)?;
    let payload_path = dir.join(format!("update-info-{}.json", uuid::Uuid::new_v4()));
    let json = serde_json::to_vec(info)?;
    mi_core::common::write_private_file_sync(&payload_path, &json)?;
    let exe = std::env::current_exe()?;
    match std::process::Command::new(exe)
        .arg("--update-ui")
        .arg("--update-payload")
        .arg(&payload_path)
        .spawn()
    {
        Ok(_) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(&payload_path);
            Err(err.into())
        }
    }
}

/// Reads and deletes a transient update payload file only if it lives directly
/// inside the trusted app data directory and stays within size limits.
pub fn load_update_payload(path: &std::path::Path) -> Option<ReleaseInfo> {
    let data_dir = paths::try_data_dir().ok()?.canonicalize().ok()?;
    let canonical = path.canonicalize().ok()?;
    if canonical.parent() != Some(data_dir.as_path()) {
        tracing::warn!(
            "refusing to read update payload outside data dir: {}",
            path.display()
        );
        return None;
    }
    let meta = std::fs::metadata(&canonical).ok()?;
    if !meta.is_file() || meta.len() > MAX_UPDATE_PAYLOAD_BYTES {
        let _ = std::fs::remove_file(&canonical);
        return None;
    }
    let bytes = std::fs::read(&canonical).ok();
    let _ = std::fs::remove_file(&canonical);
    let raw = bytes?;
    serde_json::from_slice(&raw).ok()
}

/// Sets the download-done signal on drop, so every download-thread exit path
/// (success, failure, cancellation, or panic unwind) releases `on_exit`'s wait.
struct DownloadDoneGuard(Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>);

impl Drop for DownloadDoneGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.0;
        match lock.lock() {
            Ok(mut done) => *done = true,
            Err(poisoned) => *poisoned.into_inner() = true,
        }
        cvar.notify_all();
    }
}

pub struct UpdateWindowApp {
    info: ReleaseInfo,
    config: AppConfig,
    preview_mode: bool,
    rounded_applied: bool,
    dl_rx: Option<std::sync::mpsc::Receiver<UpdateDownloadMsg>>,
    dl_cancel: Option<Arc<AtomicBool>>,
    dl_done_signal: Option<Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>>,
    dl_progress: Option<DownloadProgress>,
    dl_result: Option<DownloadResult>,
    dl_error: Option<String>,
}

impl UpdateWindowApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        config: AppConfig,
        info: ReleaseInfo,
        preview_mode: bool,
    ) -> Self {
        install_light_theme_and_fonts(&cc.egui_ctx);
        Self {
            info,
            config,
            preview_mode,
            rounded_applied: false,
            dl_rx: None,
            dl_cancel: None,
            dl_done_signal: None,
            dl_progress: None,
            dl_result: None,
            dl_error: None,
        }
    }

    fn start_download(&mut self, ctx: &egui::Context) {
        if self.dl_rx.is_some() {
            return;
        }
        if self.preview_mode {
            self.dl_error =
                Some("预览模式下不执行实际下载（正式更新时将直接下载并校验 SHA-256）".into());
            return;
        }
        let info = self.info.clone();
        let source = self.config.update_source;
        let dest_dir = directories::UserDirs::new()
            .and_then(|u| u.download_dir().map(PathBuf::from))
            .unwrap_or_else(|| self.config.receive_dir.clone());
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        // Fresh signal per download attempt: a previous thread's guard can only
        // set its own (already discarded) signal, never this attempt's.
        let done_signal = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let done_guard = DownloadDoneGuard(done_signal.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        self.dl_rx = Some(rx);
        self.dl_cancel = Some(cancel);
        self.dl_done_signal = Some(done_signal);
        self.dl_progress = Some(DownloadProgress {
            downloaded: 0,
            total: info.asset.as_ref().map_or(0, |a| a.size),
        });
        self.dl_result = None;
        self.dl_error = None;
        let ctx_wake = ctx.clone();

        if std::thread::Builder::new()
            .name("mi-update-download".into())
            .spawn(move || {
                // Dropped on every exit path (incl. panic unwind): marks the
                // download thread finished so `on_exit` stops waiting.
                let _done_guard = done_guard;
                let res = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt
                        .block_on(updater::download_release_asset(
                            &info,
                            source,
                            &dest_dir,
                            cancel_bg,
                            |p| {
                                let _ = tx.send(UpdateDownloadMsg::Progress(p));
                                ctx_wake.request_repaint();
                            },
                        ))
                        .map_err(|e| format!("{e:#}")),
                    Err(e) => Err(format!("创建下载运行时失败：{e}")),
                };
                let _ = tx.send(UpdateDownloadMsg::Done(res));
                ctx_wake.request_repaint();
            })
            .is_err()
        {
            self.dl_rx = None;
            self.dl_cancel = None;
            self.dl_done_signal = None;
            self.dl_progress = None;
            self.dl_error = Some("无法启动后台下载线程".into());
        }
    }

    fn poll_download(&mut self, ctx: &egui::Context) {
        let mut done = false;
        let mut disconnected = false;
        let mut msgs = Vec::new();
        if let Some(rx) = self.dl_rx.as_ref() {
            loop {
                match rx.try_recv() {
                    Ok(msg) => msgs.push(msg),
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        for msg in msgs {
            match msg {
                UpdateDownloadMsg::Progress(p) => {
                    self.dl_progress = Some(p);
                }
                UpdateDownloadMsg::Done(res) => {
                    done = true;
                    match res {
                        Ok(res) => {
                            self.dl_result = Some(res);
                            self.dl_error = None;
                        }
                        Err(err) => {
                            self.dl_error = Some(err);
                        }
                    }
                    ctx.request_repaint();
                }
            }
        }
        if done {
            self.dl_rx = None;
            self.dl_cancel = None;
            self.dl_done_signal = None;
        } else if disconnected {
            // Download thread exited without sending Done (e.g. panicked):
            // unstick the UI instead of leaving it in "downloading" forever.
            self.dl_rx = None;
            self.dl_cancel = None;
            self.dl_done_signal = None;
            self.dl_error = Some("下载线程意外中断，请重试".into());
        }
    }
}

impl eframe::App for UpdateWindowApp {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if !self.rounded_applied {
            win32_window::apply_rounded_corners(frame);
            self.rounded_applied = true;
        }
        self.poll_download(ctx);
        let downloading = self.dl_rx.is_some();

        let outer_frame = Frame::new()
            .fill(WIN_BG)
            .stroke(Stroke::new(1.0_f32, OUTER_BORDER))
            .inner_margin(Margin::same(20));

        egui::CentralPanel::default()
            .frame(outer_frame)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let w = ui.available_width();

                // Custom draggable header matching the main app aesthetic
                let (row_rect, _) = ui.allocate_exact_size(Vec2::new(w, 32.0), Sense::hover());
                let close_rect = Rect::from_min_size(
                    Pos2::new(row_rect.right() - 28.0, row_rect.top() + 2.0),
                    Vec2::splat(28.0),
                );
                let drag_zone = Rect::from_min_max(Pos2::ZERO, Pos2::new(UPDATE_WIN_W, 56.0));
                let ptr_down = ctx.input(|i| {
                    i.pointer.primary_pressed()
                        && i.pointer.press_origin().is_some_and(|p| {
                            drag_zone.contains(p) && !close_rect.expand(4.0).contains(p)
                        })
                });
                if ptr_down {
                    #[cfg(target_os = "windows")]
                    win32_window::begin_drag(frame);
                    #[cfg(not(target_os = "windows"))]
                    ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                }
                ui.painter().text(
                    Pos2::new(row_rect.left(), row_rect.center().y),
                    Align2::LEFT_CENTER,
                    "小米互联轻量版",
                    FontId::proportional(18.0),
                    TEXT_PRIMARY,
                );
                ui.painter().text(
                    Pos2::new(close_rect.left() - 10.0, row_rect.center().y + 1.0),
                    Align2::RIGHT_CENTER,
                    format!("{} · 发现新版本", self.info.tag),
                    FontId::proportional(12.0),
                    TEXT_MUTED,
                );
                let close_resp = ui
                    .interact(close_rect, ui.id().with("upd_close"), Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                if close_resp.hovered() {
                    ui.painter()
                        .rect_filled(close_rect, CornerRadius::same(6), BTN_SOFT_BG);
                }
                let c = close_rect.center();
                let d = 4.8_f32;
                let st = Stroke::new(
                    1.6_f32,
                    if close_resp.hovered() {
                        TEXT_PRIMARY
                    } else {
                        TEXT_MUTED
                    },
                );
                ui.painter().line_segment(
                    [Pos2::new(c.x - d, c.y - d), Pos2::new(c.x + d, c.y + d)],
                    st,
                );
                ui.painter().line_segment(
                    [Pos2::new(c.x + d, c.y - d), Pos2::new(c.x - d, c.y + d)],
                    st,
                );
                if close_resp.clicked() {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }

                ui.add_space(12.0);

                // Version banner card
                Frame::new()
                    .fill(Color32::from_rgb(239, 246, 255))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(191, 219, 254)))
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(Margin::symmetric(14, 12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("发现新版本 {}", self.info.tag))
                                    .size(16.0)
                                    .strong()
                                    .color(TEXT_PRIMARY),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if !self.info.published_at.is_empty() {
                                    ui.label(
                                        RichText::new(&self.info.published_at)
                                            .size(11.0)
                                            .color(TEXT_MUTED),
                                    );
                                }
                            });
                        });
                        ui.add_space(4.0);
                        let size_hint = self
                            .info
                            .asset
                            .as_ref()
                            .map(|a| format!("  ·  约 {}", format_bytes_mb(a.size)))
                            .unwrap_or_default();
                        ui.label(
                            RichText::new(format!(
                                "当前版本 v{}  →  最新版本 {}{}",
                                env!("CARGO_PKG_VERSION"),
                                self.info.tag,
                                size_hint
                            ))
                            .size(11.5)
                            .color(TEXT_SECONDARY),
                        );
                    });

                ui.add_space(12.0);
                ui.label(
                    RichText::new("更新内容")
                        .size(12.5)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                ui.add_space(6.0);

                // Release notes scrollable box — fills exact remaining space with zero bottom gap
                let has_status = downloading || self.dl_result.is_some() || self.dl_error.is_some();
                let reserve_bottom = if has_status { 200.0 } else { 142.0 };
                let notes_h = (ui.available_height() - reserve_bottom).max(110.0);
                Frame::new()
                    .fill(CARD_BG)
                    .stroke(Stroke::new(1.0_f32, CARD_BORDER))
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        egui::ScrollArea::vertical()
                            .max_height(notes_h)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                render_release_notes(ui, &self.info.body);
                            });
                    });

                ui.add_space(12.0);

                // Download source slider card (GitHub / 国内镜像源)
                let (scard, _) = ui.allocate_exact_size(Vec2::new(w, 52.0), Sense::hover());
                ui.painter()
                    .rect_filled(scard, CornerRadius::same(14), CARD_BG);
                ui.painter().rect_stroke(
                    scard,
                    CornerRadius::same(14),
                    Stroke::new(1.0_f32, CARD_BORDER),
                    StrokeKind::Inside,
                );
                if paint_update_source_slider(
                    ui,
                    scard,
                    14.0,
                    &mut self.config.update_source,
                    !downloading,
                ) && !self.preview_mode
                {
                    let src = self.config.update_source;
                    std::thread::spawn(move || {
                        let _ = AppConfig::save_update_source(src);
                    });
                }

                ui.add_space(12.0);

                // Progress / completion / error status
                if downloading && let Some(p) = self.dl_progress {
                    let ratio = if p.total > 0 {
                        (p.downloaded as f32 / p.total as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let text = if p.total > 0 {
                        format!(
                            "正在下载… {} / {}（{}%）",
                            format_bytes_mb(p.downloaded),
                            format_bytes_mb(p.total),
                            (ratio * 100.0).round() as i32
                        )
                    } else {
                        format!("正在下载… {}", format_bytes_mb(p.downloaded))
                    };
                    ui.label(RichText::new(text).size(11.5).color(TEXT_SECONDARY));
                    ui.add_space(5.0);
                    ui.add(
                        egui::ProgressBar::new(ratio)
                            .fill(BLUE)
                            .corner_radius(CornerRadius::same(4))
                            .desired_height(8.0),
                    );
                    ui.add_space(10.0);
                } else if let Some(ref res) = self.dl_result {
                    Frame::new()
                        .fill(GREEN_BG)
                        .stroke(Stroke::new(1.0_f32, GREEN_BORDER))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let title = if res.verified {
                                "✓ 下载完成，已通过 SHA-256 校验"
                            } else {
                                "✓ 下载完成（该版本未附带校验文件）"
                            };
                            ui.label(RichText::new(title).size(12.0).strong().color(GREEN_TEXT));
                            ui.label(
                                RichText::new(res.path.display().to_string())
                                    .size(10.5)
                                    .color(TEXT_SECONDARY),
                            );
                        });
                    ui.add_space(10.0);
                } else if let Some(ref err) = self.dl_error {
                    Frame::new()
                        .fill(Color32::from_rgb(254, 242, 242))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(254, 202, 202)))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new(err).size(11.0).color(RED));
                        });
                    ui.add_space(10.0);
                }

                // Bottom action row — full-width balanced & centered with cards above
                let mut open_file = None;
                let mut open_dir = None;
                let mut open_browser = false;
                let mut start_dl = false;
                let mut cancel_dl = false;
                let btn_h = 40.0_f32;
                let gap = 10.0_f32;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    if downloading {
                        let bw = (w - gap) * 0.5;
                        if soft_button(ui, "取消下载", Vec2::new(bw, btn_h)).clicked() {
                            cancel_dl = true;
                        }
                        ui.add_space(gap);
                        if soft_button(ui, "浏览器打开", Vec2::new(bw, btn_h)).clicked() {
                            open_browser = true;
                        }
                    } else if let Some(ref res) = self.dl_result {
                        let bw = (w - 16.0) / 3.0;
                        if primary_button(ui, "打开安装包", bw, btn_h).clicked() {
                            open_file = Some(res.path.clone());
                        }
                        ui.add_space(8.0);
                        if soft_button(ui, "打开文件夹", Vec2::new(bw, btn_h)).clicked() {
                            open_dir = res.path.parent().map(PathBuf::from);
                        }
                        ui.add_space(8.0);
                        if soft_button(ui, "浏览器打开", Vec2::new(bw, btn_h)).clicked() {
                            open_browser = true;
                        }
                    } else if self.info.asset.is_some() {
                        let label = if self.dl_error.is_some() {
                            "重试下载"
                        } else {
                            "立即下载"
                        };
                        let bw = (w - gap) * 0.5;
                        if primary_button(ui, label, bw, btn_h).clicked() {
                            start_dl = true;
                        }
                        ui.add_space(gap);
                        if soft_button(ui, "浏览器打开", Vec2::new(bw, btn_h)).clicked() {
                            open_browser = true;
                        }
                    } else if soft_button(ui, "浏览器打开", Vec2::new(w, btn_h)).clicked() {
                        open_browser = true;
                    }
                });
                if start_dl {
                    self.start_download(ctx);
                }
                if cancel_dl && let Some(flag) = &self.dl_cancel {
                    flag.store(true, std::sync::atomic::Ordering::Release);
                }
                if open_browser {
                    let _ = open::that(&self.info.html_url);
                }
                if let Some(p) = open_file {
                    let _ = open::that(p);
                }
                if let Some(dir) = open_dir {
                    let _ = open::that(dir);
                }
            });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(cancel) = &self.dl_cancel {
            cancel.store(true, std::sync::atomic::Ordering::Release);
        }
        // Briefly wait for the download thread to finish `.part` cleanup
        // before the process exits; bounded so closing never hangs.
        if let Some(signal) = &self.dl_done_signal {
            let (lock, cvar) = &**signal;
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(600);
            let mut done = match lock.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            while !*done {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let (guard, _timeout) = match cvar.wait_timeout(done, remaining) {
                    Ok(pair) => pair,
                    Err(poisoned) => poisoned.into_inner(),
                };
                done = guard;
            }
        }
    }
}

fn format_bytes_mb(bytes: u64) -> String {
    if bytes < 1024 * 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn render_release_notes(ui: &mut egui::Ui, body: &str) {
    let text = if body.trim().is_empty() {
        "暂无更新说明，可前往 GitHub Release 页面查看详情。"
    } else {
        body
    };
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            ui.add_space(5.0);
            continue;
        }
        if let Some(heading) = trimmed
            .strip_prefix("### ")
            .or_else(|| trimmed.strip_prefix("## "))
            .or_else(|| trimmed.strip_prefix("# "))
        {
            ui.add_space(2.0);
            ui.label(
                RichText::new(heading.trim())
                    .size(12.5)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.add_space(2.0);
        } else if let Some(bullet) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            ui.label(
                RichText::new(format!("• {}", bullet.replace("**", "")))
                    .size(11.5)
                    .color(TEXT_SECONDARY),
            );
        } else {
            ui.label(
                RichText::new(trimmed.replace("**", ""))
                    .size(11.5)
                    .color(TEXT_SECONDARY),
            );
        }
    }
}

fn paint_update_source_slider(
    ui: &mut egui::Ui,
    row: Rect,
    pad: f32,
    source: &mut UpdateSource,
    enabled: bool,
) -> bool {
    let is_mirror = *source == UpdateSource::Mirror;
    ui.painter().text(
        Pos2::new(row.left() + pad, row.center().y - 7.5),
        Align2::LEFT_CENTER,
        "下载源",
        FontId::proportional(13.0),
        TEXT_PRIMARY,
    );
    ui.painter().text(
        Pos2::new(row.left() + pad, row.center().y + 9.0),
        Align2::LEFT_CENTER,
        if is_mirror {
            "当前：国内镜像源（gh-proxy.com）"
        } else {
            "当前：GitHub 官方源（github.com）"
        },
        FontId::proportional(10.6),
        TEXT_MUTED,
    );
    let track_w = 136.0_f32;
    let track_h = 28.0_f32;
    let track = Rect::from_min_size(
        Pos2::new(row.right() - pad - track_w, row.center().y - track_h * 0.5),
        Vec2::new(track_w, track_h),
    );
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let resp = ui.interact(track, ui.id().with("update_source_slider"), sense);
    let resp = if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    };
    let mut changed = false;
    if enabled && resp.clicked() {
        let next = if let Some(p) = resp.interact_pointer_pos() {
            if p.x >= track.center().x {
                UpdateSource::Mirror
            } else {
                UpdateSource::GitHub
            }
        } else if is_mirror {
            UpdateSource::GitHub
        } else {
            UpdateSource::Mirror
        };
        if next != *source {
            *source = next;
            changed = true;
        }
    }
    let now_mirror = *source == UpdateSource::Mirror;
    let t = ui.ctx().animate_bool_responsive(resp.id, now_mirror);
    ui.painter()
        .rect_filled(track, CornerRadius::same(14), STEP_TRACK_BG);
    ui.painter().rect_stroke(
        track,
        CornerRadius::same(14),
        Stroke::new(1.0_f32, CARD_BORDER),
        StrokeKind::Inside,
    );
    let thumb_w = (track_w - 6.0) * 0.5;
    let thumb_x = egui::lerp(track.left() + 3.0..=track.left() + 3.0 + thumb_w, t);
    let thumb = Rect::from_min_size(
        Pos2::new(thumb_x, track.top() + 3.0),
        Vec2::new(thumb_w, track_h - 6.0),
    );
    ui.painter().rect_filled(
        thumb,
        CornerRadius::same(11),
        if enabled { BLUE } else { TOGGLE_OFF },
    );
    ui.painter().text(
        Pos2::new(track.left() + track_w * 0.25 + 1.0, track.center().y),
        Align2::CENTER_CENTER,
        "GitHub",
        FontId::proportional(11.0),
        if now_mirror {
            TEXT_SECONDARY
        } else {
            Color32::WHITE
        },
    );
    ui.painter().text(
        Pos2::new(track.left() + track_w * 0.75 - 1.0, track.center().y),
        Align2::CENTER_CENTER,
        "国内镜像",
        FontId::proportional(11.0),
        if now_mirror {
            Color32::WHITE
        } else {
            TEXT_SECONDARY
        },
    );
    changed
}

impl eframe::App for MiApp {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if !self.rounded_applied {
            win32_window::apply_rounded_corners(frame);
            self.rounded_applied = true;
        }
        self.drain_events(ctx);
        if self.send_awaiting_result {
            let now = std::time::Instant::now();
            if check_send_awaiting_timeout(
                &mut self.send_awaiting_result,
                &mut self.send_awaiting_since,
                &mut self.send_result_overlay,
                now,
            ) {
                ctx.request_repaint_after(std::time::Duration::from_millis(80));
            } else if let Some(since) = self.send_awaiting_since {
                let rem =
                    SEND_AWAITING_TIMEOUT.saturating_sub(now.saturating_duration_since(since));
                ctx.request_repaint_after(rem.max(std::time::Duration::from_millis(80)));
            }
        }
        self.poll_diagnostics(ctx);
        self.poll_dir_exists_check(ctx);
        self.poll_updates(ctx);
        self.record_window_pos(ctx);
        if let Some(dirty_at) = self.pos_dirty_at
            && dirty_at.elapsed() >= std::time::Duration::from_millis(450)
        {
            self.persist_window_pos_sync(ctx);
        }
        if let Some(tray) = &self.tray
            && let Some(action) = tray.poll_action()
        {
            match action {
                TrayAction::ShowSend => {
                    self.window_visible
                        .store(true, std::sync::atomic::Ordering::Release);
                    self.send_mode = SendUiMode::InApp;
                    self.navigate(ctx, Screen::SendFiles, true);
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
                TrayAction::ShowHub => {
                    self.window_visible
                        .store(true, std::sync::atomic::Ordering::Release);
                    self.navigate(ctx, Screen::Settings, true);
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
                TrayAction::Quit => {
                    self.persist_window_pos_sync(ctx);
                    if let Some(d) = &self.daemon {
                        d.send_shutdown_and_flush(std::time::Duration::from_millis(800));
                    }
                    self.allow_quit = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }
        let is_remote = self.daemon.as_ref().is_some_and(|d| d.is_remote_ipc);
        if ctx.input(|i| i.viewport().close_requested())
            && !self.allow_quit
            && !is_remote
            && self.config.show_tray_icon
            && self.tray.is_some()
            && self.config.setup_completed
        {
            self.window_visible
                .store(false, std::sync::atomic::Ordering::Release);
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        }

        let is_mac_pocket = cfg!(target_os = "macos") && self.screen == Screen::SendFiles;
        let outer_frame = Frame::new()
            .fill(WIN_BG)
            .stroke(Stroke::new(1.0_f32, OUTER_BORDER))
            .inner_margin(Margin::same(if is_mac_pocket { 14 } else { 20 }));

        egui::CentralPanel::default()
            .frame(outer_frame)
            .show(ctx, |ui| {
                // Exact manual vertical spacing across all pages so fixed window heights never clip!
                ui.spacing_mut().item_spacing.y = 0.0;
                #[cfg(target_os = "macos")]
                if is_mac_pocket {
                    let width = SEND_WIN_W - 28.0;
                    self.render_macos_drop_pocket(ui, ctx, width);
                    return;
                }
                let width = WIN_W - 40.0;
                self.render_header(ui, ctx, frame, width);
                ui.add_space(10.0);
                match self.screen {
                    Screen::Login => self.render_login(ui, ctx, width),
                    Screen::Settings => self.render_settings(ui, ctx, width),
                    Screen::Launch => self.render_launch(ui, ctx, width),
                    Screen::SendFiles => self.render_send_files(ui, ctx, width),
                }
            });

        self.render_modals(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if !self.preview_mode
            && self.pos_dirty_at.take().is_some()
            && let Some(pos) = self.last_outer_pos
        {
            let is_send = self.screen == Screen::SendFiles;
            let _ = AppConfig::save_window_pos(is_send, pos);
            if let Some(d) = &self.daemon {
                let _ =
                    d.tx.try_send(DaemonCommand::UpdateWindowPos { is_send, pos });
            }
        }
        // Never shut down the background daemon when closing the Settings window!
        if let Some(d) = &self.daemon
            && !d.is_remote_ipc
        {
            let _ = d.tx.try_send(DaemonCommand::Shutdown);
        }
    }
}

fn paint_tray_mode_row(ui: &mut egui::Ui, row: Rect, pad: f32, mode: &mut TrayOpenMode) -> bool {
    ui.painter().text(
        Pos2::new(row.left() + pad, row.center().y - 7.5),
        Align2::LEFT_CENTER,
        "托盘打开设置方式",
        FontId::proportional(13.0),
        TEXT_PRIMARY,
    );
    ui.painter().text(
        Pos2::new(row.left() + pad, row.center().y + 9.0),
        Align2::LEFT_CENTER,
        "双击模式支持托盘右键退出；也可在设置底栏退出",
        FontId::proportional(10.6),
        TEXT_MUTED,
    );
    let track_w = 96.0_f32;
    let track_h = 26.0_f32;
    let track = Rect::from_min_size(
        Pos2::new(row.right() - pad - track_w, row.center().y - track_h * 0.5),
        Vec2::new(track_w, track_h),
    );
    let resp = ui
        .interact(track, ui.id().with("tray_open_mode_slider"), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let mut changed = false;
    if resp.clicked() {
        let clicked_right = resp
            .interact_pointer_pos()
            .is_some_and(|p| p.x >= track.center().x);
        let next = if clicked_right {
            TrayOpenMode::RightClick
        } else if resp.interact_pointer_pos().is_some() {
            TrayOpenMode::DoubleClick
        } else if *mode == TrayOpenMode::DoubleClick {
            TrayOpenMode::RightClick
        } else {
            TrayOpenMode::DoubleClick
        };
        if next != *mode {
            *mode = next;
            changed = true;
        }
    }
    let is_right = *mode == TrayOpenMode::RightClick;
    let t = ui.ctx().animate_bool_responsive(resp.id, is_right);
    ui.painter()
        .rect_filled(track, CornerRadius::same(13), STEP_TRACK_BG);
    ui.painter().rect_stroke(
        track,
        CornerRadius::same(13),
        Stroke::new(1.0_f32, CARD_BORDER),
        StrokeKind::Inside,
    );
    let thumb_w = (track_w - 6.0) * 0.5;
    let thumb_x = egui::lerp(track.left() + 3.0..=track.left() + 3.0 + thumb_w, t);
    let thumb = Rect::from_min_size(
        Pos2::new(thumb_x, track.top() + 3.0),
        Vec2::new(thumb_w, track_h - 6.0),
    );
    ui.painter()
        .rect_filled(thumb, CornerRadius::same(10), BLUE);
    ui.painter().text(
        Pos2::new(track.left() + track_w * 0.25 + 1.0, track.center().y),
        Align2::CENTER_CENTER,
        "双击",
        FontId::proportional(11.0),
        if is_right {
            TEXT_SECONDARY
        } else {
            Color32::WHITE
        },
    );
    ui.painter().text(
        Pos2::new(track.left() + track_w * 0.75 - 1.0, track.center().y),
        Align2::CENTER_CENTER,
        "右键",
        FontId::proportional(11.0),
        if is_right {
            Color32::WHITE
        } else {
            TEXT_SECONDARY
        },
    );
    changed
}

fn paint_apple_card(ui: &egui::Ui, rect: Rect) {
    ui.painter().rect_filled(
        rect.translate(Vec2::new(0.0, 1.0)),
        CornerRadius::same(12),
        Color32::from_black_alpha(8),
    );
    ui.painter()
        .rect_filled(rect, CornerRadius::same(12), CARD_BG);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(12),
        Stroke::new(0.8_f32, CARD_BORDER),
        StrokeKind::Inside,
    );
}

fn paint_section_header(
    ui: &mut egui::Ui,
    width: f32,
    title: &str,
    action: Option<(&str, &str)>,
) -> bool {
    let (row, _) = ui.allocate_exact_size(Vec2::new(width, 22.0), Sense::hover());
    ui.painter().text(
        Pos2::new(row.left() + 6.0, row.center().y),
        Align2::LEFT_CENTER,
        title,
        FontId::proportional(11.5),
        TEXT_SECONDARY,
    );
    if let Some((label, id)) = action {
        let act_w = (label.chars().count() as f32 * 12.0 + 12.0).max(52.0);
        let act_rect = Rect::from_min_size(
            Pos2::new(row.right() - act_w, row.top()),
            Vec2::new(act_w, row.height()),
        );
        let resp = ui
            .interact(act_rect, ui.id().with(id), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        ui.painter().text(
            Pos2::new(act_rect.right() - 4.0, act_rect.center().y),
            Align2::RIGHT_CENTER,
            label,
            FontId::proportional(11.5),
            if resp.hovered() {
                BLUE_HOVER
            } else {
                BLUE_LINK
            },
        );
        return resp.clicked();
    }
    false
}

fn paint_hub_tabs(ui: &mut egui::Ui, width: f32, current: &mut HubTab) {
    let (track, _) = ui.allocate_exact_size(Vec2::new(width, 32.0), Sense::hover());
    ui.painter()
        .rect_filled(track, CornerRadius::same(9), STEP_TRACK_BG);
    let tabs = [
        (HubTab::Devices, "设备与传输"),
        (HubTab::Transfer, "传输与剪贴板"),
        (HubTab::General, "通用"),
    ];
    let seg_w = (width - 6.0) / 3.0;
    for (i, (tab, label)) in tabs.into_iter().enumerate() {
        let r = Rect::from_min_size(
            Pos2::new(track.left() + 3.0 + i as f32 * seg_w, track.top() + 3.0),
            Vec2::new(seg_w, 26.0),
        );
        let active = *current == tab;
        let resp = ui
            .interact(r, ui.id().with(("hub_tab", i)), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if active {
            ui.painter().rect_filled(
                r.translate(Vec2::new(0.0, 1.0)),
                CornerRadius::same(7),
                Color32::from_black_alpha(16),
            );
            ui.painter()
                .rect_filled(r, CornerRadius::same(7), Color32::WHITE);
            ui.painter().rect_stroke(
                r,
                CornerRadius::same(7),
                Stroke::new(0.6_f32, Color32::from_black_alpha(14)),
                StrokeKind::Inside,
            );
        } else if resp.hovered() {
            ui.painter().rect_filled(
                r,
                CornerRadius::same(7),
                Color32::from_black_alpha(8),
            );
        }
        ui.painter().text(
            r.center(),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(12.0),
            if active { TEXT_PRIMARY } else { TEXT_SECONDARY },
        );
        if resp.clicked() {
            *current = tab;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_nav_row(
    ui: &mut egui::Ui,
    row: Rect,
    pad: f32,
    title: &str,
    sub: &str,
    right_label: Option<(&str, Color32)>,
    id: &str,
) -> bool {
    let resp = ui
        .interact(row, ui.id().with(id), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.is_pointer_button_down_on() {
        ui.painter().rect_filled(
            row.shrink2(Vec2::new(4.0, 2.0)),
            CornerRadius::same(8),
            Color32::from_black_alpha(12),
        );
    } else if resp.hovered() {
        ui.painter().rect_filled(
            row.shrink2(Vec2::new(4.0, 2.0)),
            CornerRadius::same(8),
            Color32::from_black_alpha(6),
        );
    }
    ui.painter().text(
        Pos2::new(row.left() + pad, row.center().y - 8.5),
        Align2::LEFT_CENTER,
        title,
        FontId::proportional(13.0),
        TEXT_PRIMARY,
    );
    ui.painter().text(
        Pos2::new(row.left() + pad, row.center().y + 9.5),
        Align2::LEFT_CENTER,
        sub,
        FontId::proportional(11.0),
        TEXT_MUTED,
    );
    if let Some((txt, col)) = right_label {
        ui.painter().text(
            Pos2::new(row.right() - pad - 14.0, row.center().y),
            Align2::RIGHT_CENTER,
            txt,
            FontId::proportional(11.5),
            col,
        );
    }
    // Crisp Apple disclosure chevron ›
    let cx = row.right() - pad - 3.0;
    let cy = row.center().y;
    let chev = Stroke::new(1.5_f32, TEXT_MUTED);
    ui.painter()
        .line_segment([Pos2::new(cx - 3.5, cy - 4.0), Pos2::new(cx, cy)], chev);
    ui.painter()
        .line_segment([Pos2::new(cx, cy), Pos2::new(cx - 3.5, cy + 4.0)], chev);
    resp.clicked()
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    Color32::from_rgba_unmultiplied(
        (a.r() as f32 + (b.r() as f32 - a.r() as f32) * t).round() as u8,
        (a.g() as f32 + (b.g() as f32 - a.g() as f32) * t).round() as u8,
        (a.b() as f32 + (b.b() as f32 - a.b() as f32) * t).round() as u8,
        (a.a() as f32 + (b.a() as f32 - a.a() as f32) * t).round() as u8,
    )
}

fn paint_toggle_row(
    ui: &mut egui::Ui,
    row: Rect,
    pad: f32,
    title: &str,
    sub: &str,
    on: &mut bool,
    id: &str,
) -> bool {
    let toggle_w = 42.0_f32;
    let toggle_h = 24.0_f32;
    let toggle_rect = Rect::from_min_size(
        Pos2::new(
            row.right() - pad - toggle_w,
            row.center().y - toggle_h * 0.5,
        ),
        Vec2::new(toggle_w, toggle_h),
    );

    // Entire row toggles reliably with instant hover/press feedback.
    let resp = ui
        .interact(row, ui.id().with(id), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.hovered() {
        ui.painter().rect_filled(
            row.shrink2(Vec2::new(4.0, 2.0)),
            CornerRadius::same(8),
            Color32::from_black_alpha(6),
        );
    }
    ui.painter().text(
        Pos2::new(row.left() + pad, row.center().y - 9.0),
        Align2::LEFT_CENTER,
        title,
        FontId::proportional(13.0),
        TEXT_PRIMARY,
    );
    ui.painter().text(
        Pos2::new(row.left() + pad, row.center().y + 9.5),
        Align2::LEFT_CENTER,
        sub,
        FontId::proportional(11.0),
        TEXT_MUTED,
    );

    let mut changed = false;
    if resp.clicked() {
        *on = !*on;
        changed = true;
    }
    let how_on = ui.ctx().animate_bool_responsive(resp.id, *on);
    let fill = lerp_color(TOGGLE_OFF, GREEN, how_on);
    ui.painter()
        .rect_filled(toggle_rect, CornerRadius::same(12), fill);

    // Apple-style knob: subtle drop shadow + instant tactile width stretch on pointer-down.
    let pressed = resp.is_pointer_button_down_on();
    let knob_w = if pressed { 24.0_f32 } else { 20.0_f32 };
    let knob_h = 20.0_f32;
    let min_x = toggle_rect.left() + 2.0;
    let max_x = toggle_rect.right() - 2.0 - knob_w;
    let knob_x = egui::lerp(min_x..=max_x, how_on);
    let knob_rect = Rect::from_min_size(
        Pos2::new(knob_x, toggle_rect.center().y - knob_h * 0.5),
        Vec2::new(knob_w, knob_h),
    );
    ui.painter().rect_filled(
        knob_rect.translate(Vec2::new(0.0, 1.0)),
        CornerRadius::same(10),
        Color32::from_black_alpha(30),
    );
    ui.painter()
        .rect_filled(knob_rect, CornerRadius::same(10), Color32::WHITE);
    changed
}

fn primary_button(ui: &mut egui::Ui, label: &str, width: f32, height: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let pressed = resp.is_pointer_button_down_on();
    let draw_rect = if pressed {
        rect.shrink2(Vec2::new(2.0, 1.2))
    } else {
        rect
    };
    let fill = if pressed {
        BLUE_HOVER
    } else if resp.hovered() {
        Color32::from_rgb(0, 112, 238)
    } else {
        BLUE
    };
    if !pressed {
        ui.painter().rect_filled(
            draw_rect.translate(Vec2::new(0.0, 2.0)),
            CornerRadius::same(11),
            Color32::from_rgba_unmultiplied(0, 122, 255, 42),
        );
    }
    ui.painter()
        .rect_filled(draw_rect, CornerRadius::same(11), fill);
    ui.painter().text(
        draw_rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(13.8),
        Color32::WHITE,
    );
    resp
}

fn soft_button(ui: &mut egui::Ui, label: &str, size: Vec2) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    paint_button_body(
        ui,
        rect,
        &resp,
        label,
        BTN_SOFT_BG,
        BTN_SOFT_HOVER,
        TEXT_PRIMARY,
        12.0,
    );
    resp
}

fn paint_soft_button(ui: &mut egui::Ui, rect: Rect, label: &str, id: &str) -> egui::Response {
    let resp = ui
        .interact(rect, ui.id().with(id), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    paint_button_body(
        ui,
        rect,
        &resp,
        label,
        BTN_SOFT_BG,
        BTN_SOFT_HOVER,
        TEXT_PRIMARY,
        12.0,
    );
    resp
}

fn paint_preset_button(
    ui: &mut egui::Ui,
    rect: Rect,
    label: &str,
    id: impl std::hash::Hash,
) -> egui::Response {
    let resp = ui
        .interact(rect, ui.id().with(id), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    paint_button_body(
        ui,
        rect,
        &resp,
        label,
        WIN_BG,
        BTN_SOFT_HOVER,
        TEXT_SECONDARY,
        11.0,
    );
    resp
}

#[allow(clippy::too_many_arguments)]
fn paint_button_body(
    ui: &mut egui::Ui,
    rect: Rect,
    resp: &egui::Response,
    label: &str,
    bg: Color32,
    hover_bg: Color32,
    fg: Color32,
    font_size: f32,
) {
    let pressed = resp.is_pointer_button_down_on();
    let draw_rect = if pressed {
        rect.shrink2(Vec2::new(1.0, 0.8))
    } else {
        rect
    };
    let fill = if pressed || resp.hovered() {
        hover_bg
    } else {
        bg
    };
    ui.painter()
        .rect_filled(draw_rect, CornerRadius::same(8), fill);
    ui.painter().rect_stroke(
        draw_rect,
        CornerRadius::same(8),
        Stroke::new(0.8_f32, CARD_BORDER),
        StrokeKind::Inside,
    );
    ui.painter().text(
        draw_rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(font_size),
        fg,
    );
}

fn centered_link_bar(ui: &mut egui::Ui, width: f32, items: &[&str]) -> Option<usize> {
    let sep = "   ·   ";
    let font = FontId::proportional(12.0);
    let widths: Vec<f32> = items
        .iter()
        .map(|s| {
            ui.painter()
                .layout_no_wrap((*s).into(), font.clone(), TEXT_SECONDARY)
                .size()
                .x
                + 8.0
        })
        .collect();
    let sep_w = ui
        .painter()
        .layout_no_wrap(sep.into(), font.clone(), TEXT_MUTED)
        .size()
        .x;
    let total_w: f32 = widths.iter().sum::<f32>() + sep_w * items.len().saturating_sub(1) as f32;

    let (row, _) = ui.allocate_exact_size(Vec2::new(width, 22.0), Sense::hover());
    let mut x = row.center().x - total_w * 0.5;
    let mut clicked = None;
    for (i, label) in items.iter().enumerate() {
        let r = Rect::from_min_size(Pos2::new(x, row.top()), Vec2::new(widths[i], 22.0));
        let resp = ui
            .interact(r, ui.id().with(("link_bar", items[0], i)), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let color = if resp.hovered() {
            BLUE_LINK
        } else {
            TEXT_SECONDARY
        };
        ui.painter().text(
            r.center(),
            Align2::CENTER_CENTER,
            *label,
            font.clone(),
            color,
        );
        if resp.clicked() {
            clicked = Some(i);
        }
        x += widths[i];
        if i + 1 < items.len() {
            ui.painter().text(
                Pos2::new(x + sep_w * 0.5, row.center().y),
                Align2::CENTER_CENTER,
                sep,
                font.clone(),
                Color32::from_rgb(148, 163, 184),
            );
            x += sep_w;
        }
    }
    clicked
}

fn draw_device_glyph(ui: &egui::Ui, c: Pos2, device_type: u32, fg: Color32, scale: f32) {
    let stroke = Stroke::new(1.6_f32 * scale.max(1.0), fg);
    match device_type {
        // Tablet (2)
        2 => {
            let r = Rect::from_center_size(c, Vec2::new(18.0 * scale, 14.0 * scale));
            ui.painter()
                .rect_stroke(r, CornerRadius::same(2), stroke, StrokeKind::Middle);
            ui.painter()
                .circle_filled(Pos2::new(r.right() - 2.6 * scale, c.y), 1.1 * scale, fg);
        }
        // PC / Laptop (4, 21)
        4 | 21 => {
            let screen = Rect::from_center_size(
                Pos2::new(c.x, c.y - 1.5 * scale),
                Vec2::new(16.0 * scale, 11.0 * scale),
            );
            ui.painter()
                .rect_stroke(screen, CornerRadius::same(2), stroke, StrokeKind::Middle);
            ui.painter().line_segment(
                [
                    Pos2::new(c.x - 10.0 * scale, c.y + 6.0 * scale),
                    Pos2::new(c.x + 10.0 * scale, c.y + 6.0 * scale),
                ],
                stroke,
            );
        }
        // Phone (1 or default)
        _ => {
            let r = Rect::from_center_size(c, Vec2::new(12.0 * scale, 19.0 * scale));
            ui.painter()
                .rect_stroke(r, CornerRadius::same(2), stroke, StrokeKind::Middle);
            ui.painter().line_segment(
                [
                    Pos2::new(c.x - 2.2 * scale, r.bottom() - 2.5 * scale),
                    Pos2::new(c.x + 2.2 * scale, r.bottom() - 2.5 * scale),
                ],
                stroke,
            );
        }
    }
}

fn ellipsize_orb_name(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars {
        return s.to_string();
    }
    let head: String = chars[..max_chars.saturating_sub(1)].iter().collect();
    format!("{head}…")
}

#[allow(dead_code)]
fn draw_device_icon(ui: &egui::Ui, rect: Rect, device_type: u32, connected: bool) {
    let bg = if connected { GREEN_BG } else { STEP_TRACK_BG };
    let fg = if connected {
        GREEN_TEXT
    } else {
        TEXT_SECONDARY
    };
    ui.painter().rect_filled(rect, CornerRadius::same(9), bg);
    draw_device_glyph(ui, rect.center(), device_type, fg, 1.0);
}

fn draw_default_avatar(ui: &egui::Ui, rect: Rect) {
    let c = rect.center();
    let rad = rect.width() * 0.5;
    ui.painter()
        .circle_filled(c, rad, Color32::from_rgb(99, 130, 246));
    ui.painter()
        .circle_filled(Pos2::new(c.x, c.y - rad * 0.16), rad * 0.30, Color32::WHITE);
    ui.painter().circle_filled(
        Pos2::new(c.x, c.y + rad * 0.56),
        rad * 0.52,
        Color32::from_rgb(241, 245, 249),
    );
}

fn make_circular_rgba(img: &image::DynamicImage, size: u32) -> Vec<u8> {
    let resized = img.resize_to_fill(size, size, image::imageops::FilterType::CatmullRom);
    let mut raw = resized.to_rgba8().into_raw();
    let center = size as f32 * 0.5;
    let r = size as f32 * 0.5 - 0.5;
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 + 0.5 - center;
            let dy = y as f32 + 0.5 - center;
            let dist = (dx * dx + dy * dy).sqrt() - r;
            let a = (0.7 - dist).clamp(0.0, 1.0);
            let idx = ((y * size + x) * 4 + 3) as usize;
            raw[idx] = (raw[idx] as f32 * a) as u8;
        }
    }
    raw
}

fn build_dir_presets() -> Vec<(&'static str, PathBuf)> {
    #[cfg(target_os = "windows")]
    {
        let dl = directories::UserDirs::new()
            .and_then(|u| u.download_dir().map(|p| p.to_path_buf()))
            .unwrap_or_else(paths::default_receive_dir);
        let desk = directories::UserDirs::new()
            .and_then(|u| u.desktop_dir().map(|p| p.to_path_buf()))
            .unwrap_or_else(|| dl.clone());
        vec![
            ("D:\\小米互联", PathBuf::from(r"D:\小米互联服务")),
            ("下载\\接收", dl.join("MiHyperConnect")),
            ("桌面", desk),
            ("下载目录", dl),
        ]
    }
    #[cfg(not(target_os = "windows"))]
    {
        let home = directories::UserDirs::new()
            .map(|u| u.home_dir().to_path_buf())
            .unwrap_or_else(paths::data_dir);
        let dl = directories::UserDirs::new()
            .and_then(|u| u.download_dir().map(|p| p.to_path_buf()))
            .unwrap_or_else(|| home.join("Downloads"));
        let desk = directories::UserDirs::new()
            .and_then(|u| u.desktop_dir().map(|p| p.to_path_buf()))
            .unwrap_or_else(|| home.join("Desktop"));
        vec![
            ("主目录\\互传", home.join("MiHyperConnect")),
            ("下载\\接收", dl.join("MiHyperConnect")),
            ("桌面", desk),
            ("下载目录", dl),
        ]
    }
}

fn ellipsize_path(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars {
        return s.to_string();
    }
    let tail: String = chars[chars.len() - (max_chars - 12)..].iter().collect();
    let head: String = chars[..9].iter().collect();
    format!("{head}…{tail}")
}

fn draw_demo_qr(ui: &mut egui::Ui, size: f32) {
    if let Ok(code) = qrcode::QrCode::new("https://example.com/mi-hyperconnect-demo") {
        let matrix = code.to_colors();
        let w = code.width();
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), Color32::WHITE);
        let cell = (size - 16.0) / w as f32;
        for y in 0..w {
            for x in 0..w {
                if matrix[y * w + x] == qrcode::Color::Dark {
                    let r = Rect::from_min_size(
                        Pos2::new(
                            rect.left() + 8.0 + x as f32 * cell,
                            rect.top() + 8.0 + y as f32 * cell,
                        ),
                        Vec2::splat(cell),
                    );
                    ui.painter()
                        .rect_filled(r, CornerRadius::ZERO, TEXT_PRIMARY);
                }
            }
        }
    }
}

pub(crate) fn centered_caption(
    ui: &egui::Ui,
    center: Pos2,
    width: f32,
    text: &str,
    size: f32,
    color: Color32,
) {
    let mut job =
        egui::text::LayoutJob::simple(text.to_owned(), FontId::proportional(size), color, width);
    job.halign = Align::Center;
    let galley = ui.painter().layout_job(job);
    ui.painter()
        .galley(center - galley.rect.center().to_vec2(), galley, color);
}

pub(crate) fn install_light_theme_and_fonts(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::light();
    visuals.window_fill = WIN_BG;
    visuals.panel_fill = WIN_BG;
    visuals.window_stroke = Stroke::new(1.0_f32, OUTER_BORDER);
    visuals.window_corner_radius = CornerRadius::same(16);
    visuals.widgets.noninteractive.bg_fill = CARD_BG;
    visuals.widgets.inactive.bg_fill = WIN_BG;
    visuals.widgets.inactive.weak_bg_fill = WIN_BG;
    visuals.widgets.inactive.bg_stroke = Stroke::new(0.8_f32, CARD_BORDER);
    visuals.widgets.hovered.bg_stroke = Stroke::new(0.9_f32, OUTER_BORDER);
    visuals.widgets.active.bg_stroke = Stroke::new(1.2_f32, BLUE);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(8);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);
    visuals.widgets.active.corner_radius = CornerRadius::same(8);
    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(0, 122, 255, 56);
    visuals.selection.stroke = Stroke::new(1.0_f32, BLUE);
    ctx.set_visuals(visuals);
    ctx.style_mut(|s| {
        s.animation_time = 0.14;
    });

    let mut candidates = vec![
        r"C:\Windows\Fonts\MiSans-Regular.otf".to_string(),
        r"C:\Windows\Fonts\MiSans-Normal.otf".to_string(),
        r"C:\Windows\Fonts\MiSans-Regular.ttf".to_string(),
    ];
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        candidates.push(format!(
            r"{local}\Microsoft\Windows\Fonts\MiSans-Regular.otf"
        ));
        candidates.push(format!(
            r"{local}\Microsoft\Windows\Fonts\MiSans-Regular.ttf"
        ));
    }
    #[cfg(target_os = "macos")]
    if let Ok(home) = std::env::var("HOME") {
        candidates.push(format!("{home}/Library/Fonts/MiSans-Regular.otf"));
        candidates.push(format!("{home}/Library/Fonts/MiSans-Regular.ttf"));
        candidates.push(format!("{home}/Library/Fonts/Alibaba-PuHuiTi-Regular.ttf"));
    }
    #[cfg(target_os = "macos")]
    candidates.extend([
        "/Library/Fonts/MiSans-Regular.otf".to_string(),
        "/Library/Fonts/MiSans-Regular.ttf".to_string(),
        "/System/Library/Fonts/PingFang.ttc".to_string(),
        "/System/Library/Fonts/STHeiti Light.ttc".to_string(),
        "/System/Library/Fonts/STHeiti Medium.ttc".to_string(),
        "/System/Library/Fonts/Hiragino Sans GB.ttc".to_string(),
        "/System/Library/Fonts/Supplemental/Arial Unicode.ttf".to_string(),
    ]);
    candidates.extend([
        "/usr/share/fonts/opentype/misans/MiSans-Regular.otf".to_string(),
        "/usr/share/fonts/truetype/misans/MiSans-Regular.ttf".to_string(),
        r"C:\Windows\Fonts\msyh.ttc".to_string(),
        r"C:\Windows\Fonts\simhei.ttf".to_string(),
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc".to_string(),
        "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc".to_string(),
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc".to_string(),
    ]);
    let mut fonts = FontDefinitions::default();
    for path in &candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert("cjk".into(), Arc::new(FontData::from_owned(bytes)));
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(0, "cjk".into());
            fonts
                .families
                .entry(FontFamily::Monospace)
                .or_default()
                .push("cjk".into());
            break;
        }
    }
    ctx.set_fonts(fonts);
}

fn read_file_capped(path: &std::path::Path, max_bytes: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path)?;
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)?;
    if buf.len() as u64 > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "file exceeds size limit",
        ));
    }
    Ok(buf)
}

fn handle_send_dispatch_result(
    dispatch_ok: bool,
    send_awaiting_result: &mut bool,
    send_awaiting_since: &mut Option<std::time::Instant>,
    send_result_overlay: &mut Option<(bool, String, std::time::Instant)>,
    now: std::time::Instant,
) {
    if dispatch_ok {
        *send_awaiting_result = true;
        *send_awaiting_since = Some(now);
    } else {
        *send_awaiting_result = false;
        *send_awaiting_since = None;
        *send_result_overlay = Some((
            false,
            "发送请求未能送达后台服务，请稍后重试".into(),
            now + std::time::Duration::from_secs(2),
        ));
    }
}

fn handle_account_updated_send_state(
    send_awaiting_result: &mut bool,
    send_awaiting_since: &mut Option<std::time::Instant>,
) {
    *send_awaiting_result = false;
    *send_awaiting_since = None;
}

fn handle_send_channel_disconnected(
    send_awaiting_result: &mut bool,
    send_awaiting_since: &mut Option<std::time::Instant>,
    send_result_overlay: &mut Option<(bool, String, std::time::Instant)>,
    now: std::time::Instant,
) -> bool {
    if *send_awaiting_result {
        *send_awaiting_result = false;
        *send_awaiting_since = None;
        *send_result_overlay = Some((
            false,
            "与后台服务连接已断开，请重试".into(),
            now + std::time::Duration::from_secs(2),
        ));
        true
    } else {
        *send_awaiting_since = None;
        false
    }
}

fn check_send_awaiting_timeout(
    send_awaiting_result: &mut bool,
    send_awaiting_since: &mut Option<std::time::Instant>,
    send_result_overlay: &mut Option<(bool, String, std::time::Instant)>,
    now: std::time::Instant,
) -> bool {
    if *send_awaiting_result
        && send_awaiting_since
            .is_some_and(|since| now.saturating_duration_since(since) >= SEND_AWAITING_TIMEOUT)
    {
        *send_awaiting_result = false;
        *send_awaiting_since = None;
        *send_result_overlay = Some((
            false,
            "发送状态等待超时，请检查设备后重试".into(),
            now + std::time::Duration::from_secs(2),
        ));
        true
    } else {
        false
    }
}

fn handle_terminal_send_transfer(
    tr: &TransferSnapshot,
    on_send_screen: bool,
    send_awaiting_result: &mut bool,
    send_awaiting_since: &mut Option<std::time::Instant>,
    send_queue: &mut Vec<PathBuf>,
    send_result_overlay: &mut Option<(bool, String, std::time::Instant)>,
    now: std::time::Instant,
) -> bool {
    if on_send_screen && *send_awaiting_result && tr.done && tr.direction.starts_with("发送") {
        *send_awaiting_result = false;
        *send_awaiting_since = None;
        let detail = if tr.failed {
            tr.status.clone()
        } else {
            tr.direction.clone()
        };
        let seconds = if detail == crate::daemon::BLE_SEND_ERROR {
            5
        } else {
            2
        };
        *send_result_overlay = Some((
            !tr.failed,
            detail,
            now + std::time::Duration::from_secs(seconds),
        ));
        if !tr.failed {
            send_queue.clear();
        }
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn hub_keeps_ble_address_private_and_routes_mirror_to_that_peer() {
        let ctx = egui::Context::default();
        let mut app = MiApp::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            crate::daemon::test_config(),
            Screen::Settings,
            Some(4),
            Vec::new(),
            SendUiMode::InApp,
        );
        let (tx, mut requests) = tokio::sync::mpsc::channel(4);
        app.daemon = Some(DaemonHandle {
            tx,
            rx: std::sync::mpsc::channel().1,
            is_remote_ipc: true,
            shutdown_flushed: None,
        });
        let mut found = app.devices[0].clone();
        found.ip = "192.168.1.26".parse().unwrap();
        app.devices.push(found);
        let mut draw = |events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        Pos2::ZERO,
                        Vec2::new(WIN_W, WIN_H_SETTINGS),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        app.render_hub(ui, ctx, WIN_W - 40.);
                    });
                },
            )
        };
        let output = draw(vec![]);
        let labels: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => {
                    Some((t.galley.text(), t.pos + t.galley.rect.center().to_vec2()))
                }
                _ => None,
            })
            .collect();
        for expected in [
            "● 蓝牙已连接 · 跨网文字剪贴板",
            "● 局域网已连接 · 192.168.1.24",
            "已发现 · 192.168.1.26",
        ] {
            assert!(labels.iter().any(|(text, _)| *text == expected));
        }
        assert!(!labels.iter().any(|(text, _)| text.contains("192.168.1.25")));
        let pos = labels.iter().rfind(|(text, _)| *text == "投屏").unwrap().1;
        for pressed in [true, false] {
            let _ = draw(vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                },
            ]);
        }
        assert!(
            matches!(requests.try_recv(), Ok(DaemonCommand::StartMirror(peer))
            if peer.to_string() == "192.168.1.25:51888")
        );
    }

    fn sample_send_transfer(failed: bool) -> TransferSnapshot {
        TransferSnapshot {
            direction: "发送 → Xiaomi Pad".into(),
            filename: "report.pdf".into(),
            transferred: if failed { 10 } else { 100 },
            total: 100,
            status: if failed {
                "连接中断".into()
            } else {
                "已完成".into()
            },
            done: true,
            failed,
            show_popup: true,
        }
    }

    #[test]
    fn send_dispatch_failure_keeps_queue_and_sets_error_overlay() {
        let mut awaiting = false;
        let mut since = None;
        let queue = vec![PathBuf::from("keep.pdf")];
        let mut overlay = None;
        let now = std::time::Instant::now();

        handle_send_dispatch_result(false, &mut awaiting, &mut since, &mut overlay, now);
        assert!(!awaiting);
        assert!(since.is_none());
        assert_eq!(queue, vec![PathBuf::from("keep.pdf")]);
        let Some((ok, ref detail, _)) = overlay else {
            panic!("expected error overlay on try_send failure");
        };
        assert!(!ok);
        assert!(!detail.is_empty());

        handle_send_dispatch_result(true, &mut awaiting, &mut since, &mut overlay, now);
        assert!(awaiting);
        assert_eq!(since, Some(now));
        assert_eq!(queue, vec![PathBuf::from("keep.pdf")]);
    }

    #[test]
    fn send_awaiting_resets_on_timeout_and_disconnect_preserving_queue() {
        let queue = [PathBuf::from("report.pdf")];
        let t0 = std::time::Instant::now();
        let mut awaiting = true;
        let mut since = Some(t0);
        let mut overlay = None;

        assert!(!check_send_awaiting_timeout(
            &mut awaiting,
            &mut since,
            &mut overlay,
            t0 + std::time::Duration::from_secs(59),
        ));
        assert!(awaiting);
        assert!(check_send_awaiting_timeout(
            &mut awaiting,
            &mut since,
            &mut overlay,
            t0 + SEND_AWAITING_TIMEOUT,
        ));
        assert!(!awaiting);
        assert!(since.is_none());
        assert!(matches!(overlay, Some((false, _, _))));
        assert_eq!(queue.len(), 1);

        awaiting = true;
        since = Some(t0);
        overlay = None;
        assert!(handle_send_channel_disconnected(
            &mut awaiting,
            &mut since,
            &mut overlay,
            t0 + std::time::Duration::from_secs(1),
        ));
        assert!(!awaiting);
        assert!(since.is_none());
        assert!(matches!(overlay, Some((false, _, _))));
        assert_eq!(queue.len(), 1);
    }

    #[test]
    fn account_updated_resets_send_awaiting_result() {
        let mut awaiting = true;
        let mut since = Some(std::time::Instant::now());
        handle_account_updated_send_state(&mut awaiting, &mut since);
        assert!(!awaiting);
        assert!(since.is_none());
    }

    #[test]
    fn failed_send_transfer_preserves_queue_while_success_clears_it() {
        let mut awaiting = true;
        let mut since = Some(std::time::Instant::now());
        let mut queue = vec![PathBuf::from("a.pdf"), PathBuf::from("b.jpg")];
        let mut overlay = None;
        let now = std::time::Instant::now();

        assert!(handle_terminal_send_transfer(
            &sample_send_transfer(true),
            true,
            &mut awaiting,
            &mut since,
            &mut queue,
            &mut overlay,
            now,
        ));
        assert!(!awaiting);
        assert!(since.is_none());
        assert_eq!(queue.len(), 2);
        assert!(matches!(overlay, Some((false, _, _))));

        awaiting = true;
        since = Some(now);
        assert!(handle_terminal_send_transfer(
            &sample_send_transfer(false),
            true,
            &mut awaiting,
            &mut since,
            &mut queue,
            &mut overlay,
            now,
        ));
        assert!(!awaiting);
        assert!(since.is_none());
        assert!(queue.is_empty());
        assert!(matches!(overlay, Some((true, _, _))));
    }

    #[test]
    fn read_file_capped_enforces_size_limit() {
        let path = std::env::temp_dir().join(format!("mhc-cap-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, b"0123456789").unwrap();
        assert_eq!(read_file_capped(&path, 10).unwrap(), b"0123456789");
        assert!(read_file_capped(&path, 9).is_err());
        let _ = std::fs::remove_file(&path);
    }
}
