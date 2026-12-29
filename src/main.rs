#![cfg_attr(windows, windows_subsystem = "windows")]
mod acp;
mod api;
mod db;
mod design;
mod diff_view;
mod engines;
mod file_diff;
mod file_preview;
mod free;
#[cfg_attr(windows, path = "install_update_windows.rs")]
mod install_update;
mod markdown;
mod pasted_image;
mod platform;
mod provider;
mod remote;
mod run;
mod ssh;
mod store;
mod tools;
mod updates;
mod usage;
mod usage_devices;

use design::{Appearance, CONTROL};
use eframe::egui::{self, Align, Color32, Frame, Layout, Margin, RichText, Stroke, TextEdit};
use provider::{Catalog, ModelChoice, Provider, Update};
use run::{Event, Request, Run};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};
use store::{Chat, State, Turn};

const MAX_ANSWER_BYTES: usize = 256 * 1024;
const MAX_QUEUED: usize = 20;
const QUEUE_FULL: &str = "Đã có 20 tin nhắn đang chờ trong cuộc trò chuyện này.";
const ATTACHMENTS_PROMPT: &str = "Xem các mục mình vừa đính kèm.";

#[cfg(target_os = "macos")]
fn mac_task_prompt(prompt: &str) -> String {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
    }
    let mut result = format!("{prompt}\n\n[Map AI · macOS] Chỉ tìm tệp trong phạm vi công việc, tránh quét dữ liệu riêng của ứng dụng khác. Không tự mở Cài đặt hệ thống. Chỉ đề nghị cấp quyền khi xác nhận bị từ chối.");
    let lower = prompt.to_lowercase();
    if ["màn hình", "screen", "quay lại", "quay video", "ghi hình"].iter().any(|term| lower.contains(term)) {
        // Preflight only. Never call the API that displays a permission prompt.
        if unsafe { CGPreflightScreenCaptureAccess() } {
            result.push_str(" macOS đã xác nhận Map AI có quyền quay màn hình. Không yêu cầu cấp lại. Ưu tiên /usr/sbin/screencapture và kiểm tra lỗi cụ thể của công cụ.");
        } else {
            result.push_str(" Chưa xác minh được quyền quay màn hình. Nếu cần quay, thử /usr/sbin/screencapture trước và kiểm tra lỗi cụ thể.");
        }
    }
    result
}

fn main() -> eframe::Result {
    // Started by an agent CLI as its MCP server: no window, just stdio.
    if std::env::args().nth(1).as_deref() == Some(tools::PROXY_ARG) {
        std::process::exit(tools::proxy::serve());
    }
    if let Some(result) = install_update::handle_helper() {
        if let Err(error) = result {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return Ok(());
    }
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/MapAI.png"))
        .expect("embedded Map AI icon");
    let image = egui::ColorImage::from_rgba_unmultiplied(
        [icon.width as usize, icon.height as usize],
        &icon.rgba,
    );
    let settings = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1080.0, 740.0])
            .with_min_inner_size([760.0, 550.0])
            .with_icon(icon),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native(
        "Map AI",
        settings,
        Box::new(|cc| Ok(Box::new(MapAi::new(&cc.egui_ctx, image, store::root())))),
    )
}

struct DraftImage {
    path: PathBuf,
    preview: egui::TextureHandle,
}

#[derive(Clone, Copy)]
enum ImageOwner {
    Draft(u64),
    Sent { chat: u64, turn: usize },
}

type FolderResult = mpsc::Receiver<Result<Option<PathBuf>, String>>;

type AccountKey = (Provider, String);

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsSection {
    Appearance,
    Phone,
    Updates,
}

enum CatalogState {
    Loading(mpsc::Receiver<CatalogLoad>),
    Ready(Catalog),
    Failed(String),
}

struct CatalogLoad {
    catalog: Result<Catalog, String>,
    update_error: Option<String>,
    engine_changed: bool,
}

struct AuthJob {
    provider: Provider,
    codes: mpsc::Sender<String>,
    profile: String,
    chat: Option<u64>,
    logout: bool,
    forget: bool,
    stop: Arc<AtomicBool>,
    result: mpsc::Receiver<Result<(), String>>,
}

struct DiffSelection {
    preview: Option<file_preview::Preview>,
    chat: u64,
    turn: usize,
    file: PathBuf,
    current: Option<String>,
    /// Repository-relative path Git reported for `current`.
    current_path: Option<PathBuf>,
    loading: Option<mpsc::Receiver<Option<file_diff::GitDiff>>>,
    message: Option<(design::Feedback, String)>,
}

/// A rollback waiting for the user's confirmation.
struct PendingRevert {
    chat: u64,
    turn: usize,
    /// `None` rolls back every hunk of the file.
    hunk: Option<usize>,
    file: String,
    header: String,
    count: usize,
    deletes_file: bool,
}

/// Which workspace fills the window: agent chats, database, SSH or API client.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Chat,
    Db,
    Ssh,
    Api,
}

impl Mode {
    fn label(self) -> &'static str {
        match self {
            Mode::Chat => "Trò chuyện",
            Mode::Db => "Database",
            Mode::Ssh => "SSH",
            Mode::Api => "API",
        }
    }

    /// One shared workspace: shown by a single window at a time.
    fn is_shared(self) -> bool {
        self != Mode::Chat
    }
}

struct SecondaryWindow {
    id: u64,
    mode: Mode,
    active_chat: Option<u64>,
    show_turns: usize,
    selected_diff: Option<DiffSelection>,
    diff_ratio: f32,
}

impl SecondaryWindow {
    fn viewport_id(&self) -> egui::ViewportId {
        egui::ViewportId::from_hash_of(("mapai-window", self.id))
    }
}

enum WindowAction {
    OpenSmart,
    Open { mode: Mode, chat: Option<u64> },
    Focus(egui::ViewportId),
    SwapMode { requester: egui::ViewportId, mode: Mode },
}

fn scoped_id(ctx: &egui::Context, base: impl std::hash::Hash) -> egui::Id {
    let vp = ctx.viewport_id();
    if vp == egui::ViewportId::ROOT {
        egui::Id::new(base)
    } else {
        egui::Id::new((vp, base))
    }
}

struct MapAi {
    root: PathBuf,
    mode: Mode,
    /// Additional OS windows sharing the same state, chats, DB, SSH and MCP hub.
    windows: Vec<SecondaryWindow>,
    next_window_id: u64,
    window_icon: Arc<egui::IconData>,
    /// Root window state stashed while a secondary viewport is rendering.
    root_stashed: Option<(Mode, Option<u64>)>,
    /// Viewport currently being rendered (Some for a secondary window, None for root).
    rendering_vp: Option<egui::ViewportId>,
    /// Which viewport displays global modals (settings, accounts, rename, delete, etc.).
    modal_owner: egui::ViewportId,
    /// Most recently focused viewport (for background notifications / tool approvals).
    last_focused: egui::ViewportId,
    /// Last title sent to the root OS window.
    last_root_title: String,
    pending_window_actions: Vec<WindowAction>,
    /// Created the first time the SSH screen opens, then kept so sessions
    /// stay connected while the user switches back to chat.
    ssh: Option<ssh::Workspace>,
    /// Database workspace, created on first open and kept like SSH.
    db: Option<db::Workspace>,
    /// API client, created on first open and kept like SSH.
    api: Option<api::Workspace>,
    /// Saved SSH servers and databases offered to agents (None if the local port failed).
    tools: Option<Arc<tools::Hub>>,
    icon: egui::TextureHandle,
    composing_ime: bool,
    state: State,
    store_writable: bool,
    runners: HashMap<u64, Run>,
    drafts: HashMap<u64, String>,
    blocked_queue: HashSet<u64>,
    selected_diff: Option<DiffSelection>,
    /// Share of the chat area given to the diff panel.
    diff_ratio: f32,
    confirm_revert: Option<PendingRevert>,
    attachments: HashMap<u64, Vec<PathBuf>>,
    images: HashMap<u64, Vec<DraftImage>>,
    image_preview: Option<(ImageOwner, pasted_image::Preview)>,
    image_pending: Option<(u64, mpsc::Receiver<Result<pasted_image::Captured, String>>)>,
    rename: Option<(u64, String)>,
    confirm_delete: Option<u64>,
    deleting: Option<(u64, mpsc::Receiver<Result<(), String>>)>,
    show_turns: usize,
    account_panel: bool,
    settings_section: Option<SettingsSection>,
    confirm_account_removal: Option<AccountKey>,
    account_provider: Provider,
    new_profile: String,
    installed: [bool; 5],
    catalogs: HashMap<AccountKey, CatalogState>,
    auth_job: Option<AuthJob>,
    auth_code: String,
    engine_install: Option<(Provider, mpsc::Receiver<Result<(), String>>)>,
    auth_feedback: Option<(design::Feedback, String)>,
    notice: Option<String>,
    picking: Option<(u64, run::Picker, FolderResult)>,
    updater: updates::Updater,
    usage: usage::Panel,
    usage_devices: usage_devices::Panel,
    prewarmed: Option<(u64, Provider, Option<String>, ModelChoice)>,
    /// Measured (width, height) of rendered turns, to skip laying out off-screen ones.
    turn_heights: HashMap<(u64, usize), (f32, f32)>,
    /// Bridge to the Android app.
    remote: remote::Remote,
}

impl MapAi {
    fn new(ctx: &egui::Context, icon: egui::ColorImage, root: PathBuf) -> Self {
        design::configure(ctx);
        let (mut state, error) = match store::initialize(&root) {
            Ok(state) => (state, None),
            Err(e) => (
                State::default(),
                Some(format!(
                    "Không đọc được lịch sử. Map AI sẽ giữ phiên này trong RAM. {e}"
                )),
            ),
        };
        design::apply_appearance(ctx, state.appearance);
        let tools = tools::Hub::start(&root, ctx).ok();
        let remote = remote::Remote::new(&root, {
            let ctx = ctx.clone();
            move || ctx.request_repaint()
        });
        for chat in &mut state.chats {
            for turn in &mut chat.turns {
                if turn.status.as_deref() == Some("Đang chạy") {
                    turn.status = Some("Phiên trước đã gián đoạn.".into());
                }
            }
        }
        let window_icon = Arc::new(egui::IconData {
            rgba: icon.pixels.iter().flat_map(|c| c.to_array()).collect(),
            width: icon.width() as u32,
            height: icon.height() as u32,
        });
        let mut app = Self {
            root,
            mode: Mode::Chat,
            windows: Vec::new(),
            next_window_id: 1,
            window_icon,
            root_stashed: None,
            rendering_vp: None,
            modal_owner: egui::ViewportId::ROOT,
            last_focused: egui::ViewportId::ROOT,
            last_root_title: "Map AI".into(),
            pending_window_actions: Vec::new(),
            ssh: None,
            db: None,
            api: None,
            icon: ctx.load_texture("map-ai", icon, egui::TextureOptions::LINEAR),
            composing_ime: false,
            state,
            store_writable: error.is_none(),
            runners: HashMap::new(),
            drafts: HashMap::new(),
            blocked_queue: HashSet::new(),
            selected_diff: None,
            diff_ratio: 0.5,
            confirm_revert: None,
            attachments: HashMap::new(),
            images: HashMap::new(),
            image_preview: None,
            image_pending: None,
            rename: None,
            confirm_delete: None,
            deleting: None,
            show_turns: 40,
            account_panel: false,
            settings_section: None,
            confirm_account_removal: None,
            account_provider: Provider::Codex,
            new_profile: String::new(),
            installed: Provider::ALL.map(|p| p.find().is_some()),
            catalogs: HashMap::new(),
            auth_job: None,
            auth_code: String::new(),
            engine_install: None,
            auth_feedback: None,
            notice: error,
            picking: None,
            updater: updates::Updater::default(),
            usage: usage::Panel::default(),
            usage_devices: usage_devices::Panel::default(),
            prewarmed: None,
            turn_heights: HashMap::new(),
            remote,
            tools,
        };
        if app.active().is_none() {
            app.new_chat(Provider::Codex, String::new(), None);
        }
        // Reopen the screen that was showing when the app last closed.
        match app.state.workspace.as_str() {
            "db" => app.switch_to_db(ctx),
            "ssh" => app.switch_to_ssh(),
            "api" => app.switch_to_api(),
            _ => {}
        }
        // Dev builds only: open the API screen with sample requests for screenshots.
        #[cfg(debug_assertions)]
        if let Ok(spec) = std::env::var("MAPAI_START_API") {
            app.switch_to_api();
            if let Some(api) = app.api.as_mut() {
                api.debug_start(&spec, ctx);
            }
        }
        // Dev builds only: open the SSH screen in a given state for screenshots.
        #[cfg(debug_assertions)]
        if let Ok(spec) = std::env::var("MAPAI_START").map(|s| s.strip_prefix("db").map(str::to_owned).ok_or(s)) {
            match spec {
                Ok(rest) => {
                    app.switch_to_db(ctx);
                    if let (Some(db), Some(ssh)) = (app.db.as_mut(), app.ssh.as_mut()) {
                        db.debug_start(rest.trim_start_matches(':'), ssh);
                    }
                }
                Err(spec) => std::env::set_var("MAPAI_START_SSH", spec),
            }
        }
        #[cfg(debug_assertions)]
        if let Ok(spec) = std::env::var("MAPAI_START_SSH") {
            app.switch_to_ssh();
            if let Some(ssh) = app.ssh.as_mut() {
                ssh.debug_start(&spec, ctx);
            }
        }
        app
    }

    fn active(&self) -> Option<&Chat> {
        self.state
            .chats
            .iter()
            .find(|chat| Some(chat.id) == self.state.active)
    }

    fn save(&mut self) {
        if self.store_writable {
            if let Err(e) = store::save(&self.root, &self.state) {
                self.notice = Some(format!("Không lưu được lịch sử. {e}"));
            }
        }
    }

    fn new_chat(&mut self, provider: Provider, profile: String, directory: Option<PathBuf>) {
        let id = self
            .state
            .chats
            .iter()
            .map(|chat| chat.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1)
            .max(self.state.next_chat_id);
        self.state.next_chat_id = id.saturating_add(1);
        // Omit abandoned empty drafts from durable history.
        self.state.chats.retain(|chat| {
            !chat.turns.is_empty()
                || self.runners.contains_key(&chat.id)
                || self.state.pending.contains_key(&chat.id)
                || self
                    .drafts
                    .get(&chat.id)
                    .is_some_and(|draft| !draft.trim().is_empty())
                || self
                    .attachments
                    .get(&chat.id)
                    .is_some_and(|paths| !paths.is_empty())
                || self.picking.as_ref().is_some_and(|(id, ..)| *id == chat.id)
                || self
                    .images
                    .get(&chat.id)
                    .is_some_and(|images| !images.is_empty())
                || self
                    .image_pending
                    .as_ref()
                    .is_some_and(|(id, ..)| *id == chat.id)
                || chat.renamed
                || chat.pinned
        });
        self.state.chats.push(Chat {
            id,
            provider,
            profile,
            directory,
            title: "Cuộc trò chuyện mới".into(),
            pinned: false,
            renamed: false,
            previous_sessions: Vec::new(),
            context_tokens: 0,
            last_used: 0,
            remote: None,
            turns: Vec::new(),
        });
        store::sort_chats(&mut self.state);
        self.state.active = Some(id);
        self.show_turns = 40;
        self.save();
    }

    fn load_catalog(
        &mut self,
        ctx: &egui::Context,
        provider: Provider,
        profile: String,
        refresh: bool,
    ) {
        if !self.installed[provider as usize]
            || (self
                .auth_job
                .as_ref()
                .is_some_and(|job| job.provider == provider && job.profile == profile))
        {
            return;
        }
        let (send, receive) = mpsc::channel();
        self.catalogs
            .insert((provider, profile.clone()), CatalogState::Loading(receive));
        let root = self.root.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let mut engine_changed = false;
            let update_error = if refresh && engines::supported(provider) {
                let previous = provider.find();
                match engines::refresh(&root, provider) {
                    Ok(()) => {
                        engine_changed = previous != provider.find();
                        None
                    }
                    Err(error) => Some(format!(
                        "Chưa cập nhật được CLI {}. {error}",
                        provider.label()
                    )),
                }
            } else {
                None
            };
            let catalog = run::catalog(&root, provider, &profile).map_err(|e| e.to_string());
            let _ = send.send(CatalogLoad {
                catalog,
                update_error,
                engine_changed,
            });
            ctx.request_repaint();
        });
    }

    #[cfg(any(target_os = "macos", windows))]
    fn paste_image(&mut self, ctx: &egui::Context, id: u64) -> bool {
        let bytes = match pasted_image::Clipboard::read_image() {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return false,
            Err(error) => {
                self.notice = Some(error.to_string());
                return true;
            }
        };
        if self.image_pending.is_some() {
            self.notice = Some("Đợi ảnh trước xử lý xong rồi dán tiếp.".into());
            return true;
        }
        let (send, receive) = mpsc::channel();
        self.image_pending = Some((id, receive));
        let root = self.root.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ =
                send.send(pasted_image::save(&root, id, bytes).map_err(|error| error.to_string()));
            ctx.request_repaint();
        });
        true
    }

    #[cfg(target_os = "macos")]
    fn paste_file_paths(&mut self, id: u64) -> bool {
        let files = pasted_image::Clipboard::read_files();
        if files.is_empty() {
            return false;
        }
        for path in files {
            self.attach_path(id, path);
        }
        true
    }

    fn attach_path(&mut self, id: u64, path: PathBuf) {
        let paths = self.attachments.entry(id).or_default();
        if !paths.contains(&path) {
            paths.push(path);
        }
    }

    fn show_image_preview(&mut self, ctx: &egui::Context) {
        let Some((owner, preview)) = self.image_preview.as_mut() else {
            return;
        };
        let remove_label = match *owner {
            ImageOwner::Draft(_) => Some("Xoá"),
            ImageOwner::Sent { chat, .. } if self.store_writable && !self.runners.contains_key(&chat) => {
                Some("Xoá")
            }
            _ => None,
        };
        match preview.show(ctx, remove_label) {
            Some(pasted_image::PreviewAction::Close) => self.image_preview = None,
            Some(pasted_image::PreviewAction::Remove) => {
                let (owner, preview) = self.image_preview.take().expect("preview is open");
                self.remove_preview_image(owner, &preview.path);
            }
            None => {}
        }
    }

    fn remove_preview_image(&mut self, owner: ImageOwner, path: &std::path::Path) {
        match owner {
            ImageOwner::Draft(id) => {
                let Some(images) = self.images.get_mut(&id) else { return; };
                let Some(index) = images.iter().position(|image| image.path == path) else { return; };
                if let Err(error) = std::fs::remove_file(path) {
                    if error.kind() != std::io::ErrorKind::NotFound {
                        self.notice = Some(format!("Không bỏ được ảnh. {error}"));
                        return;
                    }
                }
                images.remove(index);
            }
            ImageOwner::Sent { chat, turn } => {
                let Some(index) = self.state.chats.iter().position(|item| item.id == chat) else { return; };
                let Some(turn_data) = self.state.chats[index].turns.get_mut(turn) else { return; };
                let Some(image_index) = turn_data.images.iter().position(|image| image == path) else { return; };
                let removed = turn_data.images.remove(image_index);
                if let Err(error) = store::save(&self.root, &self.state) {
                    self.state.chats[index].turns[turn].images.insert(image_index, removed);
                    self.notice = Some(format!("Không lưu được thay đổi. {error}"));
                } else {
                    self.turn_heights.remove(&(chat, turn));
                }
            }
        }
    }

    fn authorize(
        &mut self,
        ctx: &egui::Context,
        provider: Provider,
        profile: String,
        logout: bool,
    ) {
        self.usage.forget(provider, &profile);
        self.auth_feedback = None;
        self.auth_code.clear();
        let (codes, code_input) = mpsc::channel();
        let (send, result) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = Arc::clone(&stop);
        let alias = profile.clone();
        let root = self.root.clone();
        let repaint = ctx.clone();
        self.catalogs.remove(&(provider, profile.clone()));
        self.auth_job = Some(AuthJob {
            provider,
            codes,
            profile,
            chat: self.state.active,
            logout,
            forget: false,
            stop,
            result,
        });
        std::thread::spawn(move || {
            let result = run::browser_auth(&root, provider, &alias, logout, &cancel, code_input)
                .map_err(|e| {
                    if cancel.load(Ordering::Acquire) {
                        "Đã hủy đăng nhập.".into()
                    } else {
                        e.to_string()
                    }
                });
            let _ = send.send(result);
            repaint.request_repaint();
        });
    }

    fn forget_account(&mut self, ctx: &egui::Context, provider: Provider, profile: &str) {
        self.state.forget_profile(provider, profile);
        self.catalogs.remove(&(provider, profile.to_owned()));
        self.usage.forget(provider, profile);
        self.auth_feedback = Some(match store::save(&self.root, &self.state) {
            Ok(()) => (
                design::Feedback::Success,
                "Đã xóa hồ sơ khỏi Map AI.".into(),
            ),
            Err(error) => (
                design::Feedback::Error,
                format!("Không lưu được thay đổi tài khoản. {error}"),
            ),
        });
        if profile.is_empty() {
            self.load_catalog(ctx, provider, String::new(), false);
        }
    }

    fn select_account(
        &mut self,
        ctx: &egui::Context,
        id: u64,
        provider: Provider,
        profile: String,
    ) {
        self.state.prefer_profile(provider, &profile);
        if !self.runners.contains_key(&id)
            && !self.state.pending.contains_key(&id)
            && self.state.active == Some(id)
        {
            self.set_chat_account(ctx, id, provider, profile);
        }
        self.save();
    }

    fn set_chat_account(&mut self, ctx: &egui::Context, id: u64, provider: Provider, profile: String) {
        if let Some(chat) = self.state.chats.iter_mut().find(|chat| chat.id == id) {
            if chat.provider != provider || chat.profile != profile {
                chat.switch_agent(provider, profile.clone());
                self.state.set_model(provider, profile.clone(), ModelChoice::default());
                if !matches!(self.catalogs.get(&(provider, profile.clone())), Some(CatalogState::Loading(_))) {
                    self.load_catalog(ctx, provider, profile, false);
                }
            }
        }
    }

    fn install_engine(&mut self, ctx: &egui::Context, provider: Provider) {
        let (send, receive) = mpsc::channel();
        let root = self.root.clone();
        let repaint = ctx.clone();
        self.auth_feedback = None;
        self.engine_install = Some((provider, receive));
        std::thread::spawn(move || {
            let result = engines::install(&root, provider).map_err(|error| error.to_string());
            let _ = send.send(result);
            repaint.request_repaint();
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let install_result = self
            .engine_install
            .as_ref()
            .and_then(|(provider, receiver)| match receiver.try_recv() {
                Ok(result) => Some((*provider, result)),
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some((*provider, Err("Tải agent bị gián đoạn.".into())))
                }
                Err(mpsc::TryRecvError::Empty) => None,
            });
        if let Some((provider, result)) = install_result {
            self.engine_install = None;
            self.installed[provider as usize] = provider.find().is_some();
            match result {
                Ok(()) => self.authorize(ctx, provider, String::new(), false),
                Err(error) => self.auth_feedback = Some((design::Feedback::Error, error)),
            }
        }
        let mut store_changed = false;
        let mut refreshed = Vec::new();
        for ((provider, profile), state) in &mut self.catalogs {
            if let CatalogState::Loading(pending) = state {
                match pending.try_recv() {
                    Ok(CatalogLoad {
                        catalog: Ok(catalog),
                        update_error,
                        engine_changed,
                    }) => {
                        if engine_changed {
                            refreshed.push((*provider, profile.clone()));
                        }
                        if let Some(error) = update_error {
                            self.notice = Some(error);
                        }
                        if let Some(email) = &catalog.email {
                            if self.state.remember_email(*provider, profile, email) {
                                self.usage.forget(*provider, profile);
                                store_changed = true;
                            }
                        }
                        let choice = self.state.model(*provider, profile);
                        let valid = catalog.valid_choice(choice.clone());
                        if choice != valid {
                            self.state.set_model(*provider, profile.clone(), valid);
                            store_changed = true;
                        }
                        *state = CatalogState::Ready(catalog);
                    }
                    Ok(CatalogLoad {
                        catalog: Err(error),
                        update_error,
                        engine_changed,
                    }) => {
                        if engine_changed {
                            refreshed.push((*provider, profile.clone()));
                        }
                        *state = CatalogState::Failed(match update_error {
                            Some(update_error) => format!("{update_error}\n{error}"),
                            None => error,
                        });
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        *state = CatalogState::Failed("CLI đã dừng.".into())
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                }
            }
        }
        if !refreshed.is_empty() {
            self.catalogs.retain(|key, _| {
                refreshed.contains(key) || !refreshed.iter().any(|(provider, _)| *provider == key.0)
            });
        }
        if store_changed {
            self.save();
        }
        let auth_result = self
            .auth_job
            .as_ref()
            .and_then(|job| match job.result.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Disconnected) => Some(Err("CLI đã dừng.".into())),
                Err(mpsc::TryRecvError::Empty) => None,
            });
        if let Some(result) = auth_result {
            let job = self.auth_job.take().expect("active auth");
            self.auth_code.clear();
            match result {
                Ok(()) if job.forget => self.forget_account(ctx, job.provider, &job.profile),
                Ok(()) => {
                    let provider = job.provider;
                    self.usage.forget(provider, &job.profile);
                    self.state
                        .set_model(provider, job.profile.clone(), ModelChoice::default());
                    if self.state.account_email(provider, &job.profile).is_none() {
                        self.state.detach_sessions(provider, &job.profile);
                    }
                    self.save();
                    self.auth_feedback = Some((
                        design::Feedback::Success,
                        if job.logout {
                            "Đã đăng xuất. Hồ sơ vẫn được lưu."
                        } else if provider == Provider::Antigravity {
                            "Đã xác nhận kết nối Google."
                        } else {
                            "Đã đăng nhập."
                        }
                        .into(),
                    ));
                    if !job.logout {
                        if let Some(id) = job.chat {
                            self.select_account(ctx, id, provider, job.profile.clone());
                        }
                    }
                    let key = (provider, job.profile.clone());
                    if !matches!(self.catalogs.get(&key), Some(CatalogState::Loading(_))) {
                        self.load_catalog(ctx, provider, job.profile, false);
                    }
                }
                Err(error) => {
                    self.auth_feedback = Some((design::Feedback::Error, error));
                    self.load_catalog(ctx, job.provider, job.profile, false);
                }
            }
        }
        let mut finished = Vec::new();
        for (id, run) in &self.runners {
            for event in run.events().take(256) {
                let Some(chat) = self.state.chats.iter_mut().find(|chat| chat.id == *id) else {
                    break;
                };
                let index = chat.turns.len().saturating_sub(1);
                let Some(turn) = chat.turns.last_mut() else {
                    break;
                };
                self.remote.forward(*id, index, &event);
                match event {
                    Event::Update(Update::Session(session)) => {
                        if chat.provider != Provider::Free {
                            chat.use_session(session);
                        }
                    }
                    Event::Update(Update::Delta(text)) => append(&mut turn.answer, &text),
                    Event::Update(Update::Final(text)) => {
                        turn.answer.clear();
                        append(&mut turn.answer, &text);
                    }
                    Event::Update(Update::Tool(detail)) => {
                        if turn.tools.len() == 30 {
                            turn.tools.remove(0);
                        }
                        turn.tools.push(detail.chars().take(400).collect());
                    }
                    Event::Update(Update::Error(message)) => {
                        turn.status = Some(message.chars().take(500).collect());
                    }
                    Event::Update(Update::Tokens(tokens)) => {
                        if let Some((_, _, email)) = self.state.account_emails.iter().find(
                            |(provider, profile, _)| *provider == chat.provider && profile == &chat.profile,
                        ) {
                            self.usage_devices.tokens(&self.root, ctx, chat.provider, email, tokens);
                        }
                    }
                    Event::Update(Update::Context(tokens)) => chat.context_tokens = tokens,
                    Event::Files(files) => turn.changes = files,
                    Event::Done(result) => {
                        chat.last_used = usage::now();
                        turn.status = result.err();
                        self.usage.refresh_soon(chat.provider, &chat.profile);
                        finished.push(*id);
                    }
                }
            }
        }
        if !finished.is_empty() {
            for id in finished {
                self.runners.remove(&id);
            }
            self.save();
        }
        if let Some((id, kind, receiver)) = &self.picking {
            if let Ok(result) = receiver.try_recv() {
                let (id, kind) = (*id, *kind);
                self.picking = None;
                match result {
                    Ok(Some(folder)) if matches!(kind, run::Picker::Project) => {
                        if let Some(chat) = self.state.chats.iter_mut().find(|chat| chat.id == id) {
                            if chat.turns.is_empty() && !self.state.pending.contains_key(&id) {
                                chat.directory = Some(folder);
                            } else if self.state.active == Some(id) {
                                let (provider, profile) = (chat.provider, chat.profile.clone());
                                self.new_chat(provider, profile, Some(folder));
                            }
                        }
                    }
                    Ok(Some(path)) => self.attach_path(id, path),
                    Ok(None) => {}
                    Err(error) => self.notice = Some(error),
                }
                self.save();
            }
        }
        if let Some((id, receiver)) = &self.image_pending {
            if let Ok(result) = receiver.try_recv() {
                let id = *id;
                self.image_pending = None;
                match result {
                    Ok(captured) => {
                        let preview = ctx.load_texture(
                            "attachment-preview",
                            captured.preview,
                            egui::TextureOptions::LINEAR,
                        );
                        self.images.entry(id).or_default().push(DraftImage {
                            path: captured.path,
                            preview,
                        });
                    }
                    Err(error) => self.notice = Some(format!("Không đính kèm được ảnh. {error}")),
                }
            }
        }
        if let Some((id, receiver)) = &self.deleting {
            if let Ok(result) = receiver.try_recv() {
                let id = *id;
                self.deleting = None;
                match result {
                    Ok(()) => self.remove_chat(id, true),
                    Err(error) => self.notice = Some(format!("Codex chưa xóa phiên. {error}")),
                }
            }
        }
    }

    fn open_folder(&mut self, id: u64, ctx: &egui::Context) {
        self.pick_path(id, run::Picker::Project, ctx);
    }

    /// Detaches the project folder. A chat that has not started yet simply
    /// forgets it; a chat with history keeps its agent session (which is tied
    /// to that folder) and the user continues in a new chat without a folder.
    fn clear_folder(&mut self, id: u64, ctx: &egui::Context) {
        if self.runners.contains_key(&id) || self.state.pending.contains_key(&id) {
            return;
        }
        let Some(chat) = self.state.chats.iter_mut().find(|chat| chat.id == id) else {
            return;
        };
        if chat.directory.is_none() {
            return;
        }
        if chat.turns.is_empty() {
            chat.directory = None;
            self.save();
        } else {
            let (provider, profile) = (chat.provider, chat.profile.clone());
            self.new_chat(provider, profile, None);
            if let Some(active) = self.state.active {
                let composer = scoped_id(ctx, ("composer", active));
                ctx.memory_mut(|memory| memory.request_focus(composer));
            }
        }
    }

    fn pick_path(&mut self, id: u64, kind: run::Picker, ctx: &egui::Context) {
        if self.picking.is_some() {
            return;
        }
        let (send, receive) = mpsc::channel();
        self.picking = Some((id, kind, receive));
        let ctx = ctx.clone();
        run::choose_path(kind, move |result| {
            let _ = send.send(result.map_err(|e| e.to_string()));
            ctx.request_repaint();
        });
    }

    fn send(&mut self, ctx: &egui::Context, id: u64) {
        if self.deleting.as_ref().is_some_and(|(chat, _)| *chat == id)
            || self
                .image_pending
                .as_ref()
                .is_some_and(|(chat, _)| *chat == id)
        {
            return;
        }
        if !self.state.chats.iter().any(|chat| chat.id == id) {
            return;
        }
        let draft = self.drafts.get(&id).map_or("", |draft| draft.trim());
        let paths = self
            .attachments
            .get(&id)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let images = self.images.get(&id).map(Vec::as_slice).unwrap_or_default();
        if draft.is_empty() && paths.is_empty() && images.is_empty() {
            return;
        }
        if paths.iter().any(|path| !path.exists()) {
            self.notice = Some("Một đường dẫn đính kèm không còn mở được.".into());
            return;
        }
        if self.queue_full(id) {
            self.notice = Some(QUEUE_FULL.into());
            return;
        }
        let prompt = if draft.is_empty() { ATTACHMENTS_PROMPT } else { draft }.to_owned();
        let message = store::PendingMessage {
            prompt,
            attachments: self.attachments.remove(&id).unwrap_or_default(),
            images: self
                .images
                .remove(&id)
                .unwrap_or_default()
                .into_iter()
                .map(|image| image.path)
                .collect(),
            from_phone: false,
        };
        self.drafts.remove(&id);
        self.enqueue(ctx, id, message);
    }

    fn queue_full(&self, id: u64) -> bool {
        self.state.pending.get(&id).is_some_and(|queue| queue.len() >= MAX_QUEUED)
    }

    /// Adds a message to the chat's queue and starts it if the chat is idle.
    /// Shared by the desktop composer and the phone.
    fn enqueue(&mut self, ctx: &egui::Context, id: u64, message: store::PendingMessage) {
        self.state.pending.entry(id).or_default().push_back(message);
        self.notice = None;
        self.save();
        self.dispatch_queue(ctx);
    }

    fn dispatch_queue(&mut self, ctx: &egui::Context) {
        let mut ready: Vec<_> = self
            .state
            .pending
            .keys()
            .copied()
            .filter(|id| {
                !self.runners.contains_key(id)
                    && !self.blocked_queue.contains(id)
                    && !self
                        .deleting
                        .as_ref()
                        .is_some_and(|(deleting, _)| deleting == id)
            })
            .collect();
        ready.sort_unstable();
        for id in ready {
            if self.runners.len() >= 4 {
                break;
            }
            let project = |id| {
                self.state
                    .chats
                    .iter()
                    .find(|chat| chat.id == id)
                    .and_then(|chat| chat.directory.as_ref())
                    .map(|path| path.canonicalize().unwrap_or_else(|_| path.clone()))
            };
            if let Some(target) = project(id) {
                if self
                    .runners
                    .keys()
                    .filter_map(|&running| project(running))
                    .any(|running| running.starts_with(&target) || target.starts_with(running))
                {
                    continue;
                }
            }
            if !self.start_queued(ctx, id) {
                self.blocked_queue.insert(id);
            }
        }
    }

    fn start_queued(&mut self, ctx: &egui::Context, id: u64) -> bool {
        let Some(chat) = self.state.chats.iter().find(|chat| chat.id == id) else {
            return false;
        };
        let Some(message) = self.state.pending.get(&id).and_then(|queue| queue.front()) else {
            return false;
        };
        let prompt = &message.prompt;
        let paths = &message.attachments;
        if paths
            .iter()
            .chain(&message.images)
            .any(|path| !path.exists())
        {
            self.notice = Some("Tin nhắn đang chờ có tệp đính kèm không còn mở được.".into());
            return false;
        }
        let session = chat.resumable(usage::now());
        #[cfg(target_os = "macos")]
        let mac_prompt = mac_task_prompt(prompt);
        #[cfg(target_os = "macos")]
        let prompt = mac_prompt.as_str();
        // Keep formatting guidance out of stored user messages and chat history.
        let formatted = format!(
            "Formatting preference only when drafting ready-to-publish posts, captions, messages or emails: put each complete draft in its own fenced ```text block, preserving blank lines. Keep introductions and notes outside. Follow any user-specified format instead.\n\n{prompt}"
        );
        let prompt = formatted.as_str();
        let fallback_prompt = store::with_recent_history(chat, prompt, paths);
        let agent_prompt = if session.is_none() {
            fallback_prompt.clone()
        } else if store::keeps_local_sessions(chat.provider) {
            store::with_unfinished_turns(chat, prompt, paths)
        } else {
            store::with_paths(prompt, paths)
        };
        let directory = match store::workspace(&self.root, chat) {
            Ok(directory) => directory,
            Err(error) => {
                self.notice = Some(format!("Không mở được thư mục làm việc. {error}"));
                return false;
            }
        };
        if chat.provider.find().is_none() {
            self.account_provider = chat.provider;
            self.account_panel = true;
            self.modal_owner = self.window_showing_chat(id).unwrap_or(self.last_focused);
            return false;
        }
        if self
            .auth_job
            .as_ref()
            .is_some_and(|job| job.provider == chat.provider && job.profile == chat.profile)
        {
            self.notice = Some("Đợi xác thực hồ sơ này hoàn tất.".into());
            return false;
        }
        if matches!(
            self.catalogs.get(&(chat.provider, chat.profile.clone())),
            Some(CatalogState::Ready(catalog)) if catalog.signed_in == Some(false)
        ) {
            self.account_provider = chat.provider;
            self.account_panel = true;
            self.modal_owner = self.window_showing_chat(id).unwrap_or(self.last_focused);
            self.auth_feedback = Some((
                design::Feedback::Info,
                "Đăng nhập hồ sơ này để gửi tin.".into(),
            ));
            return false;
        }
        let request = Request {
            provider: chat.provider,
            workspace: directory,
            profile: chat.profile.clone(),
            model: self.turn_model(chat),
            root: self.root.clone(),
            session: session.clone(),
            track_changes: chat.directory.is_some(),
            prompt: agent_prompt,
            fallback_prompt,
            images: message.images.clone(),
            tools: self.tools.as_ref().map(|hub| hub.access(id)),
        };
        let queue = self.state.pending.get_mut(&id).expect("pending chat");
        let message = queue.pop_front().expect("pending message");
        if let Some(hub) = &self.tools {
            hub.set_phone_turn(id, message.from_phone);
        }
        if queue.is_empty() {
            self.state.pending.remove(&id);
        }
        let chat = self
            .state
            .chats
            .iter_mut()
            .find(|chat| chat.id == id)
            .expect("pending chat");
        if session.is_none() {
            chat.retire_session();
        }
        if chat.turns.is_empty() && !chat.renamed {
            chat.title = message
                .prompt
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(62)
                .collect();
        }
        chat.turns.push(Turn {
            prompt: message.prompt,
            provider: Some(chat.provider),
            images: message.images,
            attachments: message.attachments,
            answer: String::new(),
            tools: Vec::new(),
            changes: Vec::new(),
            status: Some(run::RUNNING.into()),
        });
        self.save();
        let ctx = ctx.clone();
        self.runners
            .insert(id, Run::start(request, move || ctx.request_repaint()));
        true
    }

    /// Model flags for the next turn of `chat`, matching what `send` passes.
    fn turn_model(&self, chat: &Chat) -> ModelChoice {
        let Some(CatalogState::Ready(catalog)) =
            self.catalogs.get(&(chat.provider, chat.profile.clone()))
        else {
            return ModelChoice::default();
        };
        let mut model = catalog.valid_choice(self.state.model(chat.provider, &chat.profile));
        if chat.provider == Provider::Antigravity
            && chat.directory.is_none()
            && chat.remote.is_none()
            && model.model.is_empty()
            && model.effort.is_empty()
        {
            if let Some(fast) = catalog
                .models
                .iter()
                .find(|entry| entry.id.starts_with("gemini-") && entry.id.ends_with("-flash-low"))
            {
                model.model.clone_from(&fast.id);
            }
        }
        model
    }

    /// Starts the agent of the active chat while the user is still typing, so
    /// Cursor and Antigravity skip CLI startup when the message is sent.
    fn prewarm(&mut self, ctx: &egui::Context) {
        let Some(chat) = self.active() else { return };
        if !(acp::supported(chat.provider) || chat.provider == Provider::Claude)
            || self.runners.contains_key(&chat.id)
            || !self.installed[chat.provider as usize]
            || !matches!(
                self.catalogs.get(&(chat.provider, chat.profile.clone())),
                Some(CatalogState::Ready(catalog)) if catalog.signed_in != Some(false)
            )
        {
            return;
        }
        let typing = ctx.memory(|memory| memory.has_focus(egui::Id::new(("composer", chat.id))))
            || self
                .drafts
                .get(&chat.id)
                .is_some_and(|draft| !draft.trim().is_empty());
        if !typing {
            return;
        }
        let model = self.turn_model(chat);
        let remote = (chat.provider != Provider::Claude)
            .then(|| chat.remote.clone())
            .flatten();
        // Claude spares are single-use: warm again after each finished turn.
        let generation = if chat.provider == Provider::Claude {
            Some(chat.turns.len().to_string())
        } else {
            remote
        };
        let signature = (chat.id, chat.provider, generation, model.clone());
        if self.prewarmed.as_ref() == Some(&signature) {
            return;
        }
        let (Ok(workspace), Some(binary)) =
            (store::workspace(&self.root, chat), chat.provider.find())
        else {
            return;
        };
        if chat.provider == Provider::Claude {
            // Must match the command `send` builds, or the spare is not reused.
            run::prewarm_claude(Request {
                provider: Provider::Claude,
                workspace,
                profile: chat.profile.clone(),
                model,
                root: self.root.clone(),
                session: chat.resumable(usage::now()),
                prompt: String::new(),
                fallback_prompt: String::new(),
                images: Vec::new(),
                track_changes: chat.directory.is_some(),
                tools: self.tools.as_ref().map(|hub| hub.access(chat.id)),
            });
        } else {
            let key = acp::Key::new(
                chat.provider,
                workspace,
                &model,
                (self.root.clone(), chat.profile.clone()),
                self.tools.as_ref().map(|hub| hub.access(chat.id)),
            );
            acp::prewarm(binary, key, chat.remote.clone());
        }
        self.prewarmed = Some(signature);
    }

    fn remove_chat(&mut self, id: u64, codex_deleted: bool) {
        let provider = self
            .state
            .chats
            .iter()
            .find(|chat| chat.id == id)
            .map(|chat| chat.provider);
        match store::remove_chat(&self.root, &mut self.state, id) {
            Ok(true) => {
                self.blocked_queue.remove(&id);
                if let Some(hub) = &self.tools {
                    hub.forget_chat(id);
                }
                if self
                    .selected_diff
                    .as_ref()
                    .is_some_and(|selection| selection.chat == id)
                {
                    self.selected_diff = None;
                }
                self.drafts.remove(&id);
                self.attachments.remove(&id);
                self.images.remove(&id);
                self.turn_heights.retain(|(chat, _), _| *chat != id);
                let image_folder = self.root.join("pasted-images").join(id.to_string());
                let _ = std::fs::remove_dir_all(image_folder);
                self.show_turns = 40;
                if self.active().is_none() {
                    self.new_chat(provider.unwrap_or_default(), String::new(), None);
                }
                let fallback = self.state.active;
                for win in &mut self.windows {
                    if win.active_chat == Some(id) {
                        win.active_chat = fallback;
                        win.show_turns = 40;
                    }
                    if win
                        .selected_diff
                        .as_ref()
                        .is_some_and(|selection| selection.chat == id)
                    {
                        win.selected_diff = None;
                    }
                }
                self.notice = Some(
                    if codex_deleted {
                        "Đã xóa cuộc trò chuyện trong Map AI và Codex."
                    } else {
                        "Đã xóa cuộc trò chuyện trong Map AI."
                    }
                    .into(),
                );
            }
            Ok(false) => {}
            Err(error) => {
                let message = if codex_deleted {
                    "Codex đã xóa phiên. Map AI chưa lưu được thay đổi"
                } else {
                    "Không xóa được lịch sử Map AI"
                };
                self.notice = Some(format!("{message}. {error}"));
            }
        }
    }

    fn delete_dialog(&mut self, ctx: &egui::Context) {
        let Some(id) = self.confirm_delete else {
            return;
        };
        let Some(chat) = self.state.chats.iter().find(|chat| chat.id == id) else {
            self.confirm_delete = None;
            return;
        };
        let free_sessions: Vec<String> = chat
            .sessions()
            .filter(|session| session.provider == Provider::Free)
            .map(|session| session.id.clone())
            .collect();
        let codex: Vec<_> = chat
            .sessions()
            .filter(|session| session.provider == Provider::Codex)
            .collect();
        let claude: Vec<_> = chat
            .sessions()
            .filter(|session| session.provider == Provider::Claude)
            .collect();
        let has_codex_thread = !codex.is_empty();
        let has_other_thread = chat
            .sessions()
            .any(|session| matches!(session.provider, Provider::Grok | Provider::Antigravity))
            || chat.turns.iter().any(|turn| {
                matches!(
                    turn.provider,
                    Some(Provider::Grok | Provider::Antigravity)
                )
            });
        let mut cancel = false;
        let mut delete = false;
        let mut local_only = false;
        let dialog = egui::Modal::new(egui::Id::new("delete-chat"))
            .frame(design::dialog(ctx))
            .backdrop_color(design::backdrop())
            .show(ctx, |ui| {
                ui.set_width(390.0);
                ui.label(design::headline("Xóa cuộc trò chuyện?", 21.0));
                ui.label(design::note(&chat.title));
                ui.label(if has_codex_thread || !claude.is_empty() {
                    "Xóa lịch sử trong Map AI và các phiên Claude, Codex của chat này trên máy."
                } else {
                    "Xóa vĩnh viễn lịch sử trong Map AI."
                });
                if has_other_thread {
                    ui.label(design::note("Phiên Grok, Antigravity đã lưu bên nhà cung cấp cần xóa ở đó."));
                }
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    cancel = ui.add(design::secondary("Hủy")).clicked();
                    if has_codex_thread {
                        local_only = ui.add(design::secondary("Chỉ xóa ở Map AI")).clicked();
                    }
                    delete = ui.add(design::primary(ctx, "Xóa vĩnh viễn")).clicked();
                });
            });
        if cancel || delete || local_only || dialog.should_close() {
            self.confirm_delete = None;
        }
        if delete {
            // Kilo conversations live only in Map AI's own folder.
            for session in &free_sessions {
                free::delete_session(&self.root, session);
            }
            if !claude.is_empty() {
                // A prestarted process may hold one of these sessions.
                run::drop_spare();
            }
            for session in &claude {
                if let Err(error) = run::delete_claude_session(&self.root, &session.profile, &session.id) {
                    self.notice = Some(format!("Chưa xóa được phiên Claude nên chat vẫn được giữ. {error}"));
                    return;
                }
            }
        }
        if delete && has_codex_thread {
            let root = self.root.clone();
            let (send, receive) = mpsc::channel();
            let ctx = ctx.clone();
            self.deleting = Some((id, receive));
            self.notice = Some("Đang xóa phiên Codex…".into());
            std::thread::spawn(move || {
                let _ = send.send(
                    codex
                        .iter()
                        .try_for_each(|session| {
                            run::delete_codex_thread(&root, &session.profile, &session.id)
                        })
                        .map_err(|error| error.to_string()),
                );
                ctx.request_repaint();
            });
        } else if delete || local_only {
            self.remove_chat(id, false);
        }
    }

    fn rename_dialog(&mut self, ctx: &egui::Context) {
        let palette = design::colors(ctx);
        let Some((id, name)) = &mut self.rename else {
            return;
        };
        let id = *id;
        let mut cancel = false;
        let mut save = false;
        let field_id = egui::Id::new(("rename-field", id));
        // Focus the field and select the old title the first frame the dialog shows.
        let opened_key = egui::Id::new("rename-opened");
        let first_frame = ctx.data(|data| data.get_temp::<u64>(opened_key)) != Some(id);
        let dialog = egui::Modal::new(egui::Id::new("rename-chat"))
            .frame(design::dialog(ctx))
            .backdrop_color(design::backdrop())
            .show(ctx, |ui| {
                ui.set_width(380.0);
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.horizontal(|ui| {
                    ui.label(design::headline("Đổi tên cuộc trò chuyện", 18.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if design::icon_button(ui, design::Icon::Close, "Đóng · Esc", true).clicked() {
                            cancel = true;
                        }
                    });
                });
                ui.add_space(4.0);
                ui.label(design::note("Tên mới chỉ hiển thị trong danh sách bên trái."));
                ui.add_space(16.0);
                let output = ui
                    .scope(|ui| {
                        let visuals = &mut ui.style_mut().visuals;
                        visuals.extreme_bg_color = palette.card;
                        visuals.widgets.inactive.bg_stroke =
                            Stroke::new(1.0_f32, palette.border_strong);
                        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, palette.faint);
                        visuals.selection.stroke = Stroke::new(1.5_f32, palette.accent);
                        visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(10);
                        visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(10);
                        visuals.widgets.active.corner_radius = egui::CornerRadius::same(10);
                        TextEdit::singleline(name)
                            .id(field_id)
                            .char_limit(80)
                            .font(design::font(15.0))
                            .hint_text(
                                RichText::new("Nhập tên cuộc trò chuyện")
                                    .size(15.0)
                                    .color(palette.faint),
                            )
                            .margin(Margin::symmetric(12, 9))
                            .min_size(egui::vec2(380.0, 40.0))
                            .desired_width(f32::INFINITY)
                            .show(ui)
                    })
                    .inner;
                if first_frame {
                    let mut state = output.state.clone();
                    let len = name.chars().count();
                    state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                        egui::text::CCursor::new(0),
                        egui::text::CCursor::new(len),
                    )));
                    state.store(ui.ctx(), field_id);
                    output.response.request_focus();
                }
                let enter = output.response.lost_focus()
                    && ui.input(|input| input.key_pressed(egui::Key::Enter));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(design::caption(format!("{}/80", name.chars().count())));
                });
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        save = ui
                            .add_enabled(!name.trim().is_empty(), design::primary(ctx, "Lưu"))
                            .on_hover_text("Enter")
                            .clicked()
                            || (enter && !name.trim().is_empty());
                        cancel |= ui
                            .add(design::secondary("Hủy").min_size(egui::vec2(84.0, design::CONTROL)))
                            .clicked();
                    });
                });
            });
        ctx.data_mut(|data| data.insert_temp(opened_key, id));
        if save {
            if let Some(chat) = self.state.chats.iter_mut().find(|chat| chat.id == id) {
                chat.title = name.trim().to_owned();
                chat.renamed = true;
            }
            self.rename = None;
            ctx.data_mut(|data| data.remove::<u64>(opened_key));
            self.save();
        } else if cancel || dialog.should_close() {
            self.rename = None;
            ctx.data_mut(|data| data.remove::<u64>(opened_key));
        }
    }

    fn settings(&mut self, ctx: &egui::Context, busy: bool) {
        let Some(mut section) = self.settings_section else {
            return;
        };
        let palette = design::colors(ctx);
        let mut close = false;
        let mut appearance = self.state.appearance;
        let dialog = egui::Modal::new(egui::Id::new("settings"))
            .frame(design::dialog(ctx).inner_margin(Margin::same(0)))
            .backdrop_color(design::backdrop())
            .show(ctx, |ui| {
                ui.set_width(656.0);
                ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                Frame::new().inner_margin(Margin::symmetric(18, 12)).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(design::headline("Cài đặt", 19.0));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            close = design::icon_button(ui, design::Icon::Close, "Đóng cài đặt", true).clicked();
                        });
                    });
                });
                design::divider(ui);
                ui.horizontal_top(|ui| {
                    Frame::new()
                        .fill(palette.side)
                        .corner_radius(egui::CornerRadius { sw: 16, ..egui::CornerRadius::ZERO })
                        .inner_margin(Margin::symmetric(10, 14))
                        .show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.set_width(154.0);
                                ui.set_min_height(228.0);
                                ui.spacing_mut().item_spacing.y = 3.0;
                                for (item, icon, title) in [
                                    (SettingsSection::Appearance, design::Icon::Display, "Giao diện"),
                                    (SettingsSection::Phone, design::Icon::Server, "Điện thoại"),
                                    (SettingsSection::Updates, design::Icon::Download, "Cập nhật"),
                                ] {
                                    if design::section_row(ui, icon, title, section == item).clicked() {
                                        if section != item && item == SettingsSection::Updates {
                                            self.updater.refresh(&self.root);
                                        }
                                        section = item;
                                    }
                                }
                            });
                        });
                    Frame::new().inner_margin(Margin::symmetric(22, 18)).show(ui, |ui| {
                        ui.vertical(|ui| {
                            ui.set_width(ui.available_width());
                            match section {
                                SettingsSection::Appearance => {
                                    ui.label(design::headline("Giao diện", 22.0));
                                    ui.label(design::note("Chế độ màu"));
                                    ui.add_space(12.0);
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 10.0;
                                        for mode in [Appearance::Light, Appearance::Dark] {
                                            if design::appearance_choice(ui, mode, appearance == mode).clicked() {
                                                appearance = mode;
                                            }
                                        }
                                    });
                                }
                                SettingsSection::Phone => self.remote.content(ui),
                                SettingsSection::Updates => {
                                    ui.label(design::headline("Cập nhật", 22.0));
                                    ui.add_space(6.0);
                                    self.updater.content(ui, &self.root, busy);
                                }
                            }
                        });
                    });
                });
            });
        if appearance != self.state.appearance {
            self.state.appearance = appearance;
            design::apply_appearance(ctx, appearance);
            self.save();
        }
        self.settings_section = (!close && !dialog.should_close()).then_some(section);
    }

    fn ensure_ssh(&mut self) {
        if self.ssh.is_none() {
            self.ssh = Some(ssh::Workspace::new(&self.root));
        }
    }

    fn switch_to_ssh(&mut self) {
        self.ensure_ssh();
        self.mode = Mode::Ssh;
    }

    /// The database screen also needs the SSH hosts (tunnels share them).
    fn ensure_db(&mut self, ctx: &egui::Context) {
        self.ensure_ssh();
        if self.db.is_none() {
            self.db = Some(db::Workspace::new(&self.root, ctx));
        }
    }

    fn switch_to_db(&mut self, ctx: &egui::Context) {
        self.ensure_db(ctx);
        self.mode = Mode::Db;
    }

    fn ensure_api(&mut self) {
        if self.api.is_none() {
            self.api = Some(api::Workspace::new(&self.root));
        }
    }

    fn switch_to_api(&mut self) {
        self.ensure_api();
        self.mode = Mode::Api;
    }

    /// All currently open windows as `(viewport_id, mode, active_chat)`.
    fn all_windows(&self) -> Vec<(egui::ViewportId, Mode, Option<u64>)> {
        let mut list = Vec::with_capacity(self.windows.len() + 2);
        if let Some((root_mode, root_chat)) = self.root_stashed {
            list.push((egui::ViewportId::ROOT, root_mode, root_chat));
            if let Some(vp) = self.rendering_vp {
                list.push((vp, self.mode, self.state.active));
            }
        } else {
            list.push((egui::ViewportId::ROOT, self.mode, self.state.active));
        }
        for win in &self.windows {
            list.push((win.viewport_id(), win.mode, win.active_chat));
        }
        list
    }

    fn is_mode_open(&self, mode: Mode) -> bool {
        self.all_windows().iter().any(|(_, m, _)| *m == mode)
    }

    fn count_mode(&self, mode: Mode) -> usize {
        self.all_windows().iter().filter(|(_, m, _)| *m == mode).count()
    }

    fn window_with_mode(&self, mode: Mode) -> Option<egui::ViewportId> {
        self.all_windows()
            .into_iter()
            .find(|(_, m, _)| *m == mode)
            .map(|(vp, _, _)| vp)
    }

    fn other_window_with_mode(&self, current: egui::ViewportId, mode: Mode) -> Option<egui::ViewportId> {
        self.all_windows()
            .into_iter()
            .find(|(vp, m, _)| *vp != current && *m == mode)
            .map(|(vp, _, _)| vp)
    }

    fn window_showing_chat(&self, chat_id: u64) -> Option<egui::ViewportId> {
        self.all_windows()
            .into_iter()
            .find(|(_, m, active)| *m == Mode::Chat && *active == Some(chat_id))
            .map(|(vp, _, _)| vp)
    }

    fn viewport_open(&self, target: egui::ViewportId) -> bool {
        self.all_windows().iter().any(|(vp, _, _)| *vp == target)
    }

    fn next_new_window_mode(&self) -> Mode {
        if !self.is_mode_open(Mode::Db) {
            Mode::Db
        } else if !self.is_mode_open(Mode::Ssh) {
            Mode::Ssh
        } else if !self.is_mode_open(Mode::Api) {
            Mode::Api
        } else {
            Mode::Chat
        }
    }

    fn window_title(&self, mode: Mode, active_chat: Option<u64>) -> String {
        match mode {
            Mode::Db => "Map AI · Database".into(),
            Mode::Ssh => "Map AI · SSH".into(),
            Mode::Api => "Map AI · API".into(),
            Mode::Chat => {
                if self.count_mode(Mode::Chat) > 1 {
                    if let Some(title) = active_chat
                        .and_then(|id| self.state.chats.iter().find(|c| c.id == id))
                        .map(|c| c.title.as_str())
                        .filter(|t| !t.is_empty())
                    {
                        return format!("Map AI · {title}");
                    }
                }
                "Map AI".into()
            }
        }
    }

    fn open_window(&mut self, mode: Mode, chat: Option<u64>, ctx: &egui::Context) -> egui::ViewportId {
        // Database, SSH and API each hold one shared workspace, so focus the window
        // already showing it instead of duplicating it.
        if mode.is_shared() {
            if let Some(existing) = self.window_with_mode(mode) {
                ctx.send_viewport_cmd_to(existing, egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd_to(existing, egui::ViewportCommand::Focus);
                return existing;
            }
        }
        match mode {
            Mode::Db => self.ensure_db(ctx),
            Mode::Ssh => self.ensure_ssh(),
            Mode::Api => self.ensure_api(),
            Mode::Chat => {}
        }
        let id = self.next_window_id;
        self.next_window_id += 1;
        let win = SecondaryWindow {
            id,
            mode,
            active_chat: chat.or(self.state.active),
            show_turns: 40,
            selected_diff: None,
            diff_ratio: 0.5,
        };
        let vp = win.viewport_id();
        self.windows.push(win);
        ctx.request_repaint();
        vp
    }

    fn swap_window_mode(&mut self, requester: egui::ViewportId, mode: Mode, ctx: &egui::Context) {
        let holder = self.other_window_with_mode(requester, mode);
        let current_mode = if requester == egui::ViewportId::ROOT {
            self.mode
        } else if let Some(win) = self.windows.iter().find(|w| w.viewport_id() == requester) {
            win.mode
        } else {
            return;
        };
        match mode {
            Mode::Db => self.ensure_db(ctx),
            Mode::Ssh => self.ensure_ssh(),
            Mode::Api => self.ensure_api(),
            Mode::Chat => {}
        }
        if requester == egui::ViewportId::ROOT {
            self.mode = mode;
        } else if let Some(win) = self.windows.iter_mut().find(|w| w.viewport_id() == requester) {
            win.mode = mode;
        }
        if let Some(holder_vp) = holder {
            if holder_vp == egui::ViewportId::ROOT {
                self.mode = current_mode;
            } else if let Some(win) = self.windows.iter_mut().find(|w| w.viewport_id() == holder_vp) {
                win.mode = current_mode;
                if current_mode == Mode::Chat && win.active_chat.is_none() {
                    win.active_chat = self.state.active;
                }
            }
        }
        ctx.request_repaint();
    }

    fn switch_current_mode(&mut self, mode: Mode, ctx: &egui::Context) {
        if self.mode == mode {
            return;
        }
        let current_vp = ctx.viewport_id();
        if mode.is_shared() {
            if let Some(other_vp) = self.other_window_with_mode(current_vp, mode) {
                self.pending_window_actions.push(WindowAction::Focus(other_vp));
                return;
            }
        }
        match mode {
            Mode::Chat => self.mode = Mode::Chat,
            Mode::Db => self.switch_to_db(ctx),
            Mode::Ssh => self.switch_to_ssh(),
            Mode::Api => self.switch_to_api(),
        }
    }

    fn apply_window_actions(&mut self, ctx: &egui::Context) {
        let actions = std::mem::take(&mut self.pending_window_actions);
        for action in actions {
            match action {
                WindowAction::OpenSmart => {
                    let mode = self.next_new_window_mode();
                    self.open_window(mode, None, ctx);
                }
                WindowAction::Open { mode, chat } => {
                    self.open_window(mode, chat, ctx);
                }
                WindowAction::Focus(vp) => {
                    ctx.send_viewport_cmd_to(vp, egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd_to(vp, egui::ViewportCommand::Focus);
                }
                WindowAction::SwapMode { requester, mode } => {
                    self.swap_window_mode(requester, mode, ctx);
                }
            }
        }
    }

    /// When the user closes the root window while secondary windows remain open,
    /// promote the first secondary window into root so the remaining window stays alive.
    fn promote_first_secondary(&mut self, ctx: &egui::Context) -> bool {
        if self.windows.is_empty() {
            return false;
        }
        let first = self.windows.remove(0);
        let first_vp = first.viewport_id();
        let rect_info = ctx.input(|i| i.raw.viewports.get(&first_vp).cloned());
        self.mode = first.mode;
        if let Some(chat_id) = first.active_chat {
            if self.state.chats.iter().any(|c| c.id == chat_id) {
                self.state.active = Some(chat_id);
            }
        }
        self.show_turns = first.show_turns;
        self.selected_diff = first.selected_diff;
        self.diff_ratio = first.diff_ratio;
        if self.modal_owner == first_vp {
            self.modal_owner = egui::ViewportId::ROOT;
        }
        if self.last_focused == first_vp {
            self.last_focused = egui::ViewportId::ROOT;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        if let Some(info) = rect_info {
            if let Some(outer) = info.outer_rect {
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(outer.min));
            }
            if let Some(inner) = info.inner_rect {
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(inner.size()));
            }
        }
        ctx.request_repaint();
        true
    }

    /// Stores which screen is showing so the next launch reopens it.
    fn remember_mode(&mut self) {
        let workspace = match self.mode {
            Mode::Chat => "chat",
            Mode::Db => "db",
            Mode::Ssh => "ssh",
            Mode::Api => "api",
        };
        if self.state.workspace != workspace {
            self.state.workspace = workspace.to_owned();
            self.save();
        }
    }

    /// Thin activity rail on the far left: one button per workspace plus multi-window controls.
    fn rail(&mut self, ui: &mut egui::Ui) {
        let palette = design::colors(ui.ctx());
        let current_vp = ui.ctx().viewport_id();
        let live = self.ssh.as_ref().map_or(0, |ssh| ssh.live_sessions());
        let db_busy = self.db.as_ref().is_some_and(|db| db.running() > 0);
        let api_busy = self.api.as_ref().is_some_and(|api| api.running());
        let chats_running = !self.runners.is_empty();
        egui::SidePanel::left(scoped_id(ui.ctx(), "rail"))
            .exact_width(56.0)
            .resizable(false)
            .show_separator_line(true)
            .frame(Frame::new().fill(palette.side).inner_margin(Margin {
                left: 0,
                right: 0,
                top: 14,
                bottom: 12,
            }))
            .show_inside(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    design::mark(ui, &self.icon, 26.0);
                    ui.add_space(12.0);
                    let click_new_window = ui.input(|i| i.modifiers.command || i.modifiers.shift);
                    for (mode, icon, tip, badge) in [
                        (Mode::Chat, design::Icon::Chat, "Trò chuyện với agent  ⌘1", chats_running),
                        (Mode::Db, design::Icon::Database, "Database  ⌘2", db_busy),
                        (Mode::Ssh, design::Icon::Terminal, "SSH · terminal và tệp  ⌘3", live > 0),
                        (Mode::Api, design::Icon::Api, "API · gọi thử và tạo cURL  ⌘4", api_busy),
                    ] {
                        let other_vp = self.other_window_with_mode(current_vp, mode);
                        let selected = self.mode == mode;
                        let open_elsewhere = !selected && other_vp.is_some();
                        let base_tip = if cfg!(windows) {
                            tip.replace('⌘', "Ctrl+")
                        } else {
                            tip.to_owned()
                        };
                        let full_tip = if open_elsewhere && mode.is_shared() {
                            format!("{base_tip}\nĐang mở ở cửa sổ khác · bấm để chuyển tới (chuột phải để chuyển về đây)")
                        } else {
                            format!("{base_tip}\nChuột phải hoặc bấm giữa để mở ở cửa sổ mới")
                        };
                        let (rect, response) =
                            ui.allocate_exact_size(egui::vec2(40.0, 40.0), egui::Sense::click());
                        let fill = if selected {
                            palette.accent_soft
                        } else if response.hovered() {
                            palette.hover
                        } else {
                            Color32::TRANSPARENT
                        };
                        ui.painter().rect_filled(rect, 11, fill);
                        if open_elsewhere {
                            ui.painter().rect_stroke(
                                rect.shrink(0.5),
                                11,
                                Stroke::new(1.0_f32, palette.border_strong),
                                egui::StrokeKind::Inside,
                            );
                        }
                        design::paint_icon(
                            ui.painter(),
                            rect.shrink(10.0),
                            icon,
                            if selected {
                                palette.accent
                            } else if open_elsewhere {
                                palette.ink
                            } else {
                                palette.muted
                            },
                        );
                        if badge {
                            let dot = egui::pos2(rect.right() - 8.0, rect.top() + 8.0);
                            ui.painter().circle_filled(dot, 4.5, palette.side);
                            ui.painter().circle_filled(
                                dot,
                                3.2,
                                if mode == Mode::Chat { palette.accent } else { palette.success },
                            );
                        }
                        let response = response
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(full_tip);
                        if response.middle_clicked() || (response.clicked() && click_new_window) {
                            self.pending_window_actions.push(WindowAction::Open {
                                mode,
                                chat: (mode == Mode::Chat).then_some(self.state.active).flatten(),
                            });
                        } else if response.clicked() {
                            self.switch_current_mode(mode, &ui.ctx().clone());
                        }
                        response.context_menu(|ui| {
                            ui.set_min_width(210.0);
                            if mode.is_shared() {
                                if let Some(target_vp) = other_vp {
                                    if ui
                                        .add(design::quiet(format!("Chuyển tới cửa sổ {}", mode.label())))
                                        .clicked()
                                    {
                                        self.pending_window_actions.push(WindowAction::Focus(target_vp));
                                        ui.close();
                                    }
                                    if ui.add(design::quiet("Chuyển về cửa sổ này")).clicked() {
                                        self.pending_window_actions.push(WindowAction::SwapMode {
                                            requester: current_vp,
                                            mode,
                                        });
                                        ui.close();
                                    }
                                } else if ui
                                    .add(design::quiet(format!("Mở {} ở cửa sổ mới", mode.label())))
                                    .clicked()
                                {
                                    self.pending_window_actions.push(WindowAction::Open {
                                        mode,
                                        chat: None,
                                    });
                                    ui.close();
                                }
                            } else if ui
                                .add(design::quiet("Mở Trò chuyện ở cửa sổ mới"))
                                .clicked()
                            {
                                self.pending_window_actions.push(WindowAction::Open {
                                    mode: Mode::Chat,
                                    chat: self.state.active,
                                });
                                ui.close();
                            }
                        });
                    }
                    ui.add_space(6.0);
                    let (div_rect, _) = ui.allocate_exact_size(egui::vec2(26.0, 1.0), egui::Sense::hover());
                    ui.painter().line_segment(
                        [div_rect.left_center(), div_rect.right_center()],
                        Stroke::new(1.0_f32, palette.border),
                    );
                    ui.add_space(6.0);
                    let new_tip = if cfg!(windows) {
                        "Mở cửa sổ mới  Ctrl+Shift+N\nChuột phải để chọn màn hình cần mở"
                    } else {
                        "Mở cửa sổ mới  ⌘⇧N\nChuột phải để chọn màn hình cần mở"
                    };
                    let (rect, response) =
                        ui.allocate_exact_size(egui::vec2(40.0, 40.0), egui::Sense::click());
                    if response.hovered() {
                        ui.painter().rect_filled(rect, 11, palette.hover);
                    }
                    design::paint_icon(
                        ui.painter(),
                        rect.shrink(10.0),
                        design::Icon::NewWindow,
                        if response.hovered() { palette.ink } else { palette.muted },
                    );
                    let response = response
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text(new_tip);
                    if response.clicked() {
                        self.pending_window_actions.push(WindowAction::OpenSmart);
                    }
                    response.context_menu(|ui| {
                        ui.set_min_width(210.0);
                        for mode in [Mode::Chat, Mode::Db, Mode::Ssh, Mode::Api] {
                            let label = if mode.is_shared() && self.is_mode_open(mode) {
                                format!("Chuyển tới cửa sổ {}", mode.label())
                            } else {
                                format!("Mở {} ở cửa sổ mới", mode.label())
                            };
                            if ui.add(design::quiet(label)).clicked() {
                                self.pending_window_actions.push(WindowAction::Open {
                                    mode,
                                    chat: (mode == Mode::Chat).then_some(self.state.active).flatten(),
                                });
                                ui.close();
                            }
                        }
                    });
                });
            });
    }

    fn ssh_sidebar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let palette = design::colors(ui.ctx());
        let max_width = (ui.available_width() - 536.0).max(190.0);
        let content_style = ui.style().clone();
        let widgets = &mut ui.visuals_mut().widgets;
        widgets.hovered.fg_stroke = splitter_stroke(palette, true);
        widgets.active.fg_stroke = splitter_stroke(palette, true);
        widgets.noninteractive.bg_stroke = splitter_stroke(palette, false);
        egui::SidePanel::left(scoped_id(ui.ctx(), "ssh-sidebar"))
            .default_width(224.0)
            .width_range(190.0..=max_width)
            .resizable(true)
            .show_separator_line(true)
            .frame(Frame::new().fill(palette.side).inner_margin(Margin {
                left: 12,
                right: 12,
                top: 15,
                bottom: 12,
            }))
            .show_inside(ui, |ui| {
                ui.set_style(content_style.clone());
                ui.spacing_mut().item_spacing.y = 2.0;
                if let Some(ssh) = self.ssh.as_mut() {
                    ssh.sidebar(ui, ctx);
                }
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    if design::nav_row(ui, design::Icon::Settings, "Cài đặt", self.updater.available())
                        .clicked()
                    {
                        self.settings_section = Some(SettingsSection::Appearance);
                        self.modal_owner = ui.ctx().viewport_id();
                    }
                    ui.add_space(6.0);
                    design::divider(ui);
                    ui.add_space(4.0);
                });
            });
        ui.set_style(content_style);
    }

    fn db_sidebar(&mut self, ui: &mut egui::Ui) {
        let palette = design::colors(ui.ctx());
        let max_width = (ui.available_width() - 536.0).max(190.0);
        let content_style = ui.style().clone();
        let widgets = &mut ui.visuals_mut().widgets;
        widgets.hovered.fg_stroke = splitter_stroke(palette, true);
        widgets.active.fg_stroke = splitter_stroke(palette, true);
        widgets.noninteractive.bg_stroke = splitter_stroke(palette, false);
        egui::SidePanel::left(scoped_id(ui.ctx(), "db-sidebar"))
            .default_width(224.0)
            .width_range(190.0..=max_width)
            .resizable(true)
            .show_separator_line(true)
            .frame(Frame::new().fill(palette.side).inner_margin(Margin {
                left: 12,
                right: 12,
                top: 15,
                bottom: 12,
            }))
            .show_inside(ui, |ui| {
                ui.set_style(content_style.clone());
                ui.spacing_mut().item_spacing.y = 2.0;
                if let (Some(db), Some(ssh)) = (self.db.as_mut(), self.ssh.as_mut()) {
                    db.sidebar(ui, ssh);
                }
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    if design::nav_row(ui, design::Icon::Settings, "Cài đặt", self.updater.available())
                        .clicked()
                    {
                        self.settings_section = Some(SettingsSection::Appearance);
                        self.modal_owner = ui.ctx().viewport_id();
                    }
                    ui.add_space(6.0);
                    design::divider(ui);
                    ui.add_space(4.0);
                });
            });
        ui.set_style(content_style);
    }

    fn api_sidebar(&mut self, ui: &mut egui::Ui) {
        let palette = design::colors(ui.ctx());
        let max_width = (ui.available_width() - 536.0).max(190.0);
        let content_style = ui.style().clone();
        let widgets = &mut ui.visuals_mut().widgets;
        widgets.hovered.fg_stroke = splitter_stroke(palette, true);
        widgets.active.fg_stroke = splitter_stroke(palette, true);
        widgets.noninteractive.bg_stroke = splitter_stroke(palette, false);
        egui::SidePanel::left(scoped_id(ui.ctx(), "api-sidebar"))
            .default_width(224.0)
            .width_range(190.0..=max_width)
            .resizable(true)
            .show_separator_line(true)
            .frame(Frame::new().fill(palette.side).inner_margin(Margin {
                left: 12,
                right: 12,
                top: 15,
                bottom: 12,
            }))
            .show_inside(ui, |ui| {
                ui.set_style(content_style.clone());
                ui.spacing_mut().item_spacing.y = 2.0;
                if let Some(api) = self.api.as_mut() {
                    api.sidebar(ui);
                }
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    if design::nav_row(ui, design::Icon::Settings, "Cài đặt", self.updater.available())
                        .clicked()
                    {
                        self.settings_section = Some(SettingsSection::Appearance);
                        self.modal_owner = ui.ctx().viewport_id();
                    }
                    ui.add_space(6.0);
                    design::divider(ui);
                    ui.add_space(4.0);
                });
            });
        ui.set_style(content_style);
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        let palette = design::colors(ui.ctx());
        let max_width = (ui.available_width() - 536.0).max(190.0);
        let content_style = ui.style().clone();
        // SidePanel uses these strokes to paint its native resize handle.
        let widgets = &mut ui.visuals_mut().widgets;
        widgets.hovered.fg_stroke = splitter_stroke(palette, true);
        widgets.active.fg_stroke = splitter_stroke(palette, true);
        widgets.noninteractive.bg_stroke = splitter_stroke(palette, false);
        egui::SidePanel::left(scoped_id(ui.ctx(), "history"))
            .default_width(224.0)
            .width_range(190.0..=max_width)
            .resizable(true)
            .show_separator_line(true)
            .frame(Frame::new().fill(palette.side).inner_margin(Margin {
                left: 12,
                right: 12,
                top: 15,
                bottom: 12,
            }))
            .show_inside(ui, |ui| {
                ui.set_style(content_style.clone());
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.horizontal(|ui| {
                    ui.add_space(4.0);
                    design::mark(ui, &self.icon, 24.0);
                    ui.add_space(2.0);
                    ui.label(design::headline("Map AI", 17.0));
                });
                ui.add_space(19.0);
                if design::new_chat_button(ui).clicked() {
                    // A new chat keeps the engine and account but never inherits the
                    // previous chat's project folder: the user picks one explicitly.
                    let (provider, profile) = self
                        .active()
                        .map(|chat| (chat.provider, chat.profile.clone()))
                        .unwrap_or_default();
                    self.new_chat(provider, profile, None);
                    if let Some(id) = self.state.active {
                        let composer_id = scoped_id(ui.ctx(), ("composer", id));
                        ui.memory_mut(|memory| memory.request_focus(composer_id));
                    }
                }
                ui.add_space(21.0);
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    ui.label(design::caption("Gần đây"));
                });
                ui.add_space(4.0);
                let mut select = None;
                let mut pin = None;
                egui::ScrollArea::vertical()
                    .scroll_bar_visibility(
                        egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                    )
                    .auto_shrink([false, false])
                    .max_height((ui.available_height() - 83.0).max(40.0))
                    .show_rows(ui, 33.0, self.state.chats.len(), |ui, rows| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        for row in rows {
                            let chat = &self.state.chats[self.state.chats.len() - row - 1];
                            let running = self.runners.contains_key(&chat.id);
                            let deleting =
                                self.deleting.as_ref().is_some_and(|(id, _)| *id == chat.id);
                            let dot = if running {
                                palette.accent
                            } else {
                                design::provider_color(chat.provider).gamma_multiply(0.55)
                            };
                            ui.push_id(chat.id, |ui| {
                                let response = design::list_row(
                                    ui,
                                    &chat.title,
                                    self.state.active == Some(chat.id),
                                    Some(dot),
                                    chat.pinned.then_some(design::Icon::Pin),
                                    33.0,
                                )
                                .on_hover_text(if running {
                                    format!("{} · đang chạy", chat.provider.label())
                                } else {
                                    chat.provider.label().to_owned()
                                });
                                if response.clicked() {
                                    select = Some(chat.id);
                                }
                                response.context_menu(|ui| {
                                    ui.set_min_width(190.0);
                                    if ui.add(design::quiet("Mở ở cửa sổ mới")).clicked() {
                                        self.pending_window_actions.push(WindowAction::Open {
                                            mode: Mode::Chat,
                                            chat: Some(chat.id),
                                        });
                                        ui.close();
                                    }
                                    if ui.add(design::quiet("Đổi tên")).clicked() {
                                        self.rename = Some((chat.id, chat.title.clone()));
                                        self.modal_owner = ui.ctx().viewport_id();
                                        ui.close();
                                    }
                                    if ui
                                        .add(design::quiet(if chat.pinned {
                                            "Bỏ ghim"
                                        } else {
                                            "Ghim cuộc trò chuyện"
                                        }))
                                        .clicked()
                                    {
                                        pin = Some(chat.id);
                                        ui.close();
                                    }
                                    ui.separator();
                                    let can_delete = !running
                                        && !deleting
                                        && self.deleting.is_none()
                                        && self.store_writable
                                        && !self
                                            .image_pending
                                            .as_ref()
                                            .is_some_and(|(id, _)| *id == chat.id)
                                        && !self
                                            .picking
                                            .as_ref()
                                            .is_some_and(|(id, ..)| *id == chat.id);
                                    if ui
                                        .add_enabled(
                                            can_delete,
                                            egui::Button::new(
                                                RichText::new("Xóa cuộc trò chuyện")
                                                    .size(13.0)
                                                    .color(palette.accent),
                                            )
                                            .frame_when_inactive(false)
                                            .min_size(egui::vec2(0.0, 28.0)),
                                        )
                                        .clicked()
                                    {
                                        self.confirm_delete = Some(chat.id);
                                        self.modal_owner = ui.ctx().viewport_id();
                                        ui.close();
                                    }
                                });
                            });
                        }
                    });
                if let Some(id) = pin {
                    if let Some(chat) = self.state.chats.iter_mut().find(|chat| chat.id == id) {
                        chat.pinned = !chat.pinned;
                    }
                    store::sort_chats(&mut self.state);
                    self.save();
                }
                if let Some(id) = select {
                    if self.state.active != Some(id) {
                        self.state.active = Some(id);
                        self.show_turns = 40;
                        self.save();
                    }
                }
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    if design::nav_row(ui, design::Icon::User, "Tài khoản", false).clicked() {
                        self.account_provider =
                            self.active().map(|chat| chat.provider).unwrap_or_default();
                        self.installed = Provider::ALL.map(|p| p.find().is_some());
                        self.account_panel = true;
                        self.modal_owner = ui.ctx().viewport_id();
                    }
                    if design::nav_row(
                        ui,
                        design::Icon::Settings,
                        "Cài đặt",
                        self.updater.available(),
                    ).clicked() {
                        self.settings_section = Some(SettingsSection::Appearance);
                        self.modal_owner = ui.ctx().viewport_id();
                    }
                    ui.add_space(6.0);
                    design::divider(ui);
                    ui.add_space(4.0);
                });
            });
        ui.set_style(content_style);
    }

    /// Model and effort pickers, drawn compactly inside the composer.
    fn model_picker(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        provider: Provider,
        profile: &str,
        busy: bool,
    ) {
        let palette = design::colors(ctx);
        let key = (provider, profile.to_owned());
        let authenticating = self
            .auth_job
            .as_ref()
            .is_some_and(|job| job.provider == provider && job.profile == profile);
        if !self.catalogs.contains_key(&key) && !authenticating {
            self.load_catalog(ctx, provider, key.1.clone(), false);
        }
        let state = self.catalogs.get(&key);
        let mut choice = match state {
            Some(CatalogState::Ready(catalog)) => {
                catalog.valid_choice(self.state.model(provider, profile))
            }
            _ => ModelChoice::default(),
        };
        let original = choice.clone();
        let mut refresh = false;
        let can_refresh = !authenticating
            && !matches!(state, Some(CatalogState::Loading(_)))
            && self.installed[provider as usize];
        ui.scope(|ui| {
            flat_controls(ui);
            match state {
                Some(CatalogState::Ready(catalog)) if catalog.signed_in == Some(false) => {
                    ui.label(design::note("Đăng nhập để chọn model"));
                }
                Some(CatalogState::Ready(catalog)) => {
                    let default = catalog
                        .models
                        .iter()
                        .find(|model| model.id == catalog.default_model);
                    let label = catalog
                        .models
                        .iter()
                        .find(|m| m.id == choice.model)
                        .map(|m| m.label.clone())
                        .unwrap_or_else(|| match default {
                            Some(model) => format!("Mặc định · {}", model.label),
                            None => "Model mặc định".into(),
                        });
                    ui.add_enabled_ui(!busy, |ui| {
                        egui::ComboBox::from_id_salt(scoped_id(ui.ctx(), "conversation-model"))
                            .selected_text(design::medium(label.clone(), 13.0).color(palette.muted))
                            .width((text_width(ui, &label, 13.0) + 30.0).min(168.0))
                            .truncate()
                            .height(360.0)
                            .show_ui(ui, |ui| {
                                ui.set_min_width(220.0);
                                ui.selectable_value(
                                    &mut choice.model,
                                    String::new(),
                                    "Mặc định của CLI",
                                );
                                for model in &catalog.models {
                                    ui.selectable_value(
                                        &mut choice.model,
                                        model.id.clone(),
                                        &model.label,
                                    );
                                }
                                if can_refresh {
                                    ui.separator();
                                    refresh =
                                        ui.add(design::quiet("Làm mới danh sách model")).clicked();
                                }
                            })
                            .response
                            .on_hover_text("Chọn model");
                        if choice.model != original.model {
                            choice.effort.clear();
                        }
                        let current = catalog
                            .models
                            .iter()
                            .find(|m| m.id == choice.model)
                            .or_else(|| choice.model.is_empty().then_some(default).flatten());
                        if let Some(model) = current.filter(|m| !m.efforts.is_empty()) {
                            // "Mặc định" means the CLI decides; never show the
                            // model's default level as if the user had picked it.
                            let caption = if choice.effort.is_empty() {
                                "Mặc định"
                            } else {
                                effort_label(&choice.effort)
                            };
                            let default_hint = (!model.default_effort.is_empty()).then(|| {
                                format!(
                                    "Mặc định của model: {}",
                                    effort_label(&model.default_effort)
                                )
                            });
                            let response = egui::ComboBox::from_id_salt(scoped_id(ui.ctx(), "conversation-effort"))
                                .selected_text(design::medium(caption, 13.0).color(palette.muted))
                                .width(text_width(ui, caption, 13.0) + 30.0)
                                .show_ui(ui, |ui| {
                                    ui.set_min_width(150.0);
                                    let item = ui.selectable_value(
                                        &mut choice.effort,
                                        String::new(),
                                        "Mặc định",
                                    );
                                    if let Some(hint) = &default_hint {
                                        item.on_hover_text(hint);
                                    }
                                    for effort in &model.efforts {
                                        ui.selectable_value(
                                            &mut choice.effort,
                                            effort.clone(),
                                            effort_label(effort),
                                        );
                                    }
                                })
                                .response;
                            response.on_hover_text(match &default_hint {
                                Some(hint) if choice.effort.is_empty() => {
                                    format!("Mức suy luận · {hint}")
                                }
                                _ => "Mức suy luận".to_owned(),
                            });
                        }
                    });
                }
                Some(CatalogState::Loading(_)) => {
                    ui.add(egui::Spinner::new().size(12.0).color(palette.faint));
                    ui.label(design::note("Đang tải model…"));
                }
                Some(CatalogState::Failed(error)) => {
                    let response = ui
                        .add(
                            egui::Button::new(design::note("Chưa tải được model · thử lại"))
                                .frame_when_inactive(false),
                        )
                        .on_hover_text(error);
                    refresh |= can_refresh && response.clicked();
                }
                None => {
                    ui.label(design::note("Model mặc định"));
                }
            }
        });
        if refresh {
            self.load_catalog(ctx, provider, key.1.clone(), true);
        }
        if choice != original {
            self.state.set_model(provider, key.1, choice);
            self.save();
        }
    }

    fn header(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let palette = design::colors(ctx);
        let Some(chat) = self.active() else {
            return;
        };
        let id = chat.id;
        let provider = chat.provider;
        let profile = chat.profile.clone();
        let busy = self.runners.contains_key(&id)
            || self.state.pending.contains_key(&id)
            || self
                .deleting
                .as_ref()
                .is_some_and(|(deleting, _)| *deleting == id);
        let mut select = provider;
        let mut account = profile.clone();
        let mut manage_accounts = false;
        let account_label = self.account_name(provider, &profile);
        let (status, connected) = self.account_status(provider, &profile);
        let available = self.installed[provider as usize]
            && !matches!(status, "Đang xác thực…" | "Đã đăng xuất");
        ui.horizontal(|ui| {
            ui.set_min_height(CONTROL);
            let wide = ui.available_width() > 680.0;
            let options = Provider::ALL.map(|provider| (provider, provider.label()));
            if let Some(choice) = design::segmented(ui, &options, provider, !busy) {
                select = choice;
            }
            if busy && self.runners.contains_key(&id) {
                let spinner = ui.add(egui::Spinner::new().size(12.0).color(palette.accent));
                spinner.on_hover_text("Đang chạy");
                if wide {
                    ui.label(RichText::new("Đang chạy").size(12.5).color(palette.accent));
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(hub) = &self.tools {
                    tools::ui::auto_reads_chip(ui, hub, id);
                }
                if ui
                    .add(design::secondary(RichText::new("Hạn mức").size(13.0)))
                    .on_hover_text("Số dư và thời gian đặt lại của tài khoản")
                    .clicked()
                {
                    self.usage.open();
                    self.modal_owner = ui.ctx().viewport_id();
                }
                ui.add_enabled_ui(!busy, |ui| {
                    let label = if status == "Đã đăng xuất" {
                        format!("{account_label} · {status}")
                    } else {
                        account_label.clone()
                    };
                    let max_width = (ui.available_width() - 8.0).clamp(78.0, 245.0);
                    let width = (text_width(ui, &label, 13.0) + 36.0).clamp(78.0, max_width);
                    egui::ComboBox::from_id_salt(scoped_id(ui.ctx(), "conversation-account"))
                        .selected_text(RichText::new(&label).size(13.0).color(if connected {
                            palette.ink
                        } else {
                            palette.muted
                        }))
                        .width(width)
                        .truncate()
                        .show_ui(ui, |ui| {
                            ui.set_min_width(240.0);
                            for alias in std::iter::once("").chain(
                                self.state
                                    .profiles
                                    .iter()
                                    .filter(|(p, _)| *p == provider)
                                    .map(|(_, name)| name.as_str()),
                            ) {
                                let name = self.account_name(provider, alias);
                                let (status, connected) = self.account_status(provider, alias);
                                let label = if connected {
                                    name
                                } else {
                                    format!("{name} · {status}")
                                };
                                ui.selectable_value(&mut account, alias.to_owned(), label);
                            }
                            ui.separator();
                            if ui.add(design::quiet("Quản lý tài khoản…")).clicked() {
                                manage_accounts = true;
                                ui.close();
                            }
                        })
                        .response
                        .on_hover_text(status);
                });
            });
        });
        let account_name = self.account_name(provider, &profile);
        if ui.ctx().viewport_id() == self.modal_owner {
            self.usage
                .show(ui, &self.root, provider, &profile, &account_name, available);
        }
        if let (Some(quota), Some(email)) = (
            self.usage.observation.take(),
            self.state.account_email(provider, &profile),
        ) {
            self.usage_devices.quota(&self.root, ui.ctx(), provider, email, quota);
        }
        if manage_accounts {
            self.account_provider = provider;
            self.account_panel = true;
            self.modal_owner = ui.ctx().viewport_id();
        }
        if select != provider {
            let preferred = self.state.preferred_profile(select).to_owned();
            self.select_account(ctx, id, select, preferred);
        } else if account != profile {
            self.select_account(ctx, id, provider, account);
        }
    }

    fn open_diff(&mut self, ctx: &egui::Context, chat: u64, turn: usize, target: &str, preview: bool) {
        let Some(file) = file_diff::reference(target) else {
            return;
        };
        let Some(conversation) = self.state.chats.iter().find(|item| item.id == chat) else {
            return;
        };
        let Some(entry) = conversation.turns.get(turn) else {
            return;
        };
        let mut selection = DiffSelection {
            chat,
            turn,
            file,
            current: None,
            current_path: None,
            loading: None,
            preview: None,
            message: None,
        };
        if preview {
            // Never connect to a network share supplied by a Markdown link.
            if selection.file.to_string_lossy().starts_with("//") {
                return;
            }
            let path = if selection.file.is_absolute() {
                selection.file.clone()
            } else {
                let root = conversation.directory.clone().unwrap_or_else(|| {
                    self.root.join("chat-workspaces").join(chat.to_string())
                });
                root.join(&selection.file)
            };
            selection.preview = Some(file_preview::Preview::new(ctx, path));
        } else if file_diff::matching_file(&entry.changes, conversation.directory.as_deref(), target)
            .is_none()
            && entry.status.as_deref() != Some("Đang chạy")
        {
            if let Some(root) = conversation.directory.clone() {
                let path = selection.file.clone();
                let ctx = ctx.clone();
                let (send, receive) = mpsc::channel();
                selection.loading = Some(receive);
                std::thread::spawn(move || {
                    let _ = send.send(file_diff::current_git_diff(&root, &path));
                    ctx.request_repaint();
                });
            }
        }
        self.selected_diff = Some(selection);
    }

    /// Draws the diff beside the chat. Returns the panel and the whole chat area
    /// so the splitter can be drawn after the conversation.
    fn diff_panel(&mut self, ui: &mut egui::Ui, id: u64) -> Option<(egui::Rect, egui::Rect)> {
        let palette = design::colors(ui.ctx());
        let area = ui.available_rect_before_wrap();
        let selection = self
            .selected_diff
            .as_mut()
            .filter(|selection| selection.chat == id)?;
        if let Some(receiver) = &selection.loading {
            match receiver.try_recv() {
                Ok(value) => {
                    if let Some(diff) = value {
                        selection.current = Some(diff.patch);
                        selection.current_path = diff.path;
                    }
                    selection.loading = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => selection.loading = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let chat = self.state.chats.iter().find(|chat| chat.id == id)?;
        let turn = chat.turns.get(selection.turn)?;
        let running = self.runners.contains_key(&id);
        let file = file_diff::matching_file(
            &turn.changes,
            chat.directory.as_deref(),
            &selection.file.to_string_lossy(),
        )
        .and_then(|path| turn.changes.iter().find(|change| change.path == path));
        let path = file
            .map(|file| file.path.clone())
            .or_else(|| selection.current_path.clone())
            .unwrap_or_else(|| selection.file.clone());
        let patch = match file {
            Some(file) => Some(file.patch.as_str()),
            None => selection.current.as_deref(),
        }
        .filter(|patch| !patch.is_empty());
        let parsed = patch.map(diff_view::cached);
        let can_revert = !running && chat.directory.is_some();
        let waiting = selection.loading.is_some()
            || running && selection.turn == chat.turns.len().saturating_sub(1);
        let reverted_all = file.is_some_and(|file| file.patch.is_empty());
        let from_turn = file.is_some();

        let total = area.width();
        let width = diff_width(total, total * self.diff_ratio);
        let mut close = false;
        let mut dismiss = false;
        let mut request: Option<Option<usize>> = None;
        let message = selection.message.clone();
        let panel = egui::SidePanel::right(scoped_id(ui.ctx(), "file-diff"))
            .resizable(false)
            .show_separator_line(false)
            .exact_width(width)
            .frame(Frame::new().fill(palette.canvas).inner_margin(Margin {
                left: 16,
                right: 14,
                top: 12,
                bottom: 14,
            }))
            .show_inside(ui, |ui| {
                if let Some(preview) = &mut selection.preview {
                    close = preview.show(ui);
                    return;
                }
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    close = design::icon_button(ui, design::Icon::Close, "Đóng (Esc)", true)
                        .clicked();
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if let Some(parsed) = parsed.as_ref().filter(|p| !p.hunks.is_empty()) {
                            if can_revert && parsed.hunks.iter().all(|hunk| hunk.complete) {
                                let label = "Hoàn tác tất cả";
                                let size =
                                    egui::vec2(diff_view::revert_button_width(ui, label), 26.0);
                                let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                                if diff_view::revert_button(
                                    ui,
                                    rect,
                                    egui::Id::new(("revert-all", id)),
                                    label,
                                    "Hoàn tác mọi thay đổi trong tệp này",
                                )
                                .clicked()
                                {
                                    request = Some(None);
                                }
                            }
                            diff_view::stats(ui, parsed.added, parsed.removed);
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let name = path
                                .file_name()
                                .unwrap_or(path.as_os_str())
                                .to_string_lossy()
                                .into_owned();
                            ui.add(
                                egui::Label::new(design::headline(&name, 14.5))
                                    .truncate()
                                    .selectable(false),
                            )
                            .on_hover_text(path.display().to_string());
                            if let Some(parent) = path
                                .parent()
                                .filter(|parent| !parent.as_os_str().is_empty())
                            {
                                ui.add(
                                    egui::Label::new(design::note(
                                        parent.display().to_string().replace('\\', "/"),
                                    ))
                                    .truncate()
                                    .selectable(false),
                                );
                            }
                        });
                    });
                });
                ui.add_space(4.0);
                if let Some((kind, text)) = &message {
                    dismiss = design::feedback(ui, *kind, text, true);
                    ui.add_space(4.0);
                }
                match parsed.as_ref().filter(|parsed| !parsed.hunks.is_empty()) {
                    Some(parsed) => {
                        ui.label(design::note(if from_turn {
                            "Thay đổi trong lượt này"
                        } else {
                            "Thay đổi Git hiện tại so với HEAD"
                        }));
                        ui.add_space(2.0);
                        Frame::new()
                            .fill(palette.card)
                            .stroke(Stroke::new(1.0_f32, palette.border))
                            .corner_radius(8)
                            .inner_margin(Margin::same(1))
                            .show(ui, |ui| {
                                if let Some(diff_view::Action::Revert(hunk)) = diff_view::show(
                                    ui,
                                    ("diff", id, selection.turn, &path),
                                    parsed,
                                    can_revert,
                                ) {
                                    request = Some(Some(hunk));
                                }
                            });
                    }
                    None if waiting => {
                        ui.horizontal(|ui| {
                            ui.add(egui::Spinner::new().size(12.0).color(palette.faint));
                            ui.label(design::note("Đang chờ dữ liệu thay đổi…"));
                        });
                    }
                    None if reverted_all => {
                        ui.label(design::note("Đã hoàn tác toàn bộ thay đổi của tệp này."));
                    }
                    None => {
                        ui.label(design::note("Không có diff đã lưu cho tệp này."));
                    }
                }
            });
        if dismiss {
            selection.message = None;
        }
        if let (Some(target), Some(parsed)) = (request, parsed.as_ref()) {
            let file = path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned();
            let (header, count, deletes_file) = match target {
                Some(index) => match parsed.hunks.get(index) {
                    Some(hunk) => (
                        hunk.header
                            .split(" @@")
                            .next()
                            .map(|head| format!("{head} @@"))
                            .unwrap_or_default(),
                        1,
                        hunk.old_start == 0 && hunk.old_len == 0,
                    ),
                    None => (String::new(), 0, false),
                },
                None => (
                    String::new(),
                    parsed.hunks.len(),
                    parsed.hunks.len() == 1
                        && parsed.hunks[0].old_start == 0
                        && parsed.hunks[0].old_len == 0,
                ),
            };
            if count > 0 {
                self.confirm_revert = Some(PendingRevert {
                    chat: id,
                    turn: selection.turn,
                    hunk: target,
                    file,
                    header,
                    count,
                    deletes_file,
                });
                self.modal_owner = ui.ctx().viewport_id();
            }
        }
        if close
            || self.confirm_revert.is_none()
                && self.image_preview.is_none()
                && ui.input(|input| input.key_pressed(egui::Key::Escape))
        {
            self.selected_diff = None;
        }
        Some((panel.response.rect, area))
    }

    /// Draggable divider between the conversation and the diff panel.
    fn splitter(&mut self, ui: &mut egui::Ui, panel: egui::Rect, area: egui::Rect) {
        let palette = design::colors(ui.ctx());
        let x = panel.left();
        let handle = egui::Rect::from_x_y_ranges(x - 5.0..=x + 7.0, panel.y_range());
        let id = scoped_id(ui.ctx(), "diff-splitter");
        let response = ui.interact(handle, id, egui::Sense::click_and_drag());
        let grab = id.with("grab-offset");
        if response.drag_started() {
            let offset = ui.input(|input| input.pointer.press_origin()).map_or(0.0, |pointer| pointer.x - x);
            ui.data_mut(|data| data.insert_temp(grab, offset));
        }
        let dragging = response.dragged();
        let active = dragging || response.hovered();
        if active {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        if dragging || response.drag_stopped() {
            if let Some(pointer) = response.interact_pointer_pos() {
                let offset = ui.data(|data| data.get_temp::<f32>(grab)).unwrap_or_default();
                let width = diff_width(area.width(), area.right() - pointer.x + offset);
                self.diff_ratio = width / area.width().max(1.0);
                ui.ctx().request_repaint();
            }
        }
        if response.double_clicked() {
            self.diff_ratio = 0.5;
            ui.ctx().request_repaint();
        }
        ui.painter().line_segment(
            [egui::pos2(x, panel.top()), egui::pos2(x, panel.bottom())],
            splitter_stroke(palette, active),
        );
    }

    fn revert_dialog(&mut self, ctx: &egui::Context) {
        let palette = design::colors(ctx);
        let Some(pending) = &self.confirm_revert else {
            return;
        };
        let mut cancel = false;
        let mut confirm = false;
        let dialog = egui::Modal::new(egui::Id::new("confirm-revert"))
            .frame(design::dialog(ctx))
            .backdrop_color(design::backdrop())
            .show(ctx, |ui| {
                ui.set_width(400.0);
                ui.horizontal(|ui| {
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(30.0, 30.0), egui::Sense::hover());
                    ui.painter()
                        .circle_filled(rect.center(), 15.0, palette.accent_soft);
                    diff_view::undo_icon(ui.painter(), rect.shrink(7.0), palette.accent);
                    ui.label(design::headline("Bạn chắc chắn muốn hoàn tác?", 19.0));
                });
                ui.add_space(4.0);
                let what = match pending.hunk {
                    Some(_) => format!(
                        "Đoạn {} trong {} sẽ được khôi phục về nội dung trước khi sửa.",
                        pending.header, pending.file
                    ),
                    None => format!(
                        "Toàn bộ {} đoạn thay đổi trong {} sẽ được khôi phục về như trước.",
                        pending.count, pending.file
                    ),
                };
                ui.label(RichText::new(what).size(13.5).color(palette.ink));
                if pending.deletes_file {
                    ui.label(
                        RichText::new("Tệp này được tạo mới nên sẽ bị xoá khỏi ổ đĩa.")
                            .size(13.0)
                            .color(palette.accent),
                    );
                }
                ui.label(design::note("Thay đổi được ghi trực tiếp vào tệp trên ổ đĩa."));
                ui.add_space(10.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    confirm = ui.add(design::primary(ctx, "Hoàn tác")).clicked()
                        || ui.input(|input| input.key_pressed(egui::Key::Enter));
                    cancel = ui.add(design::secondary("Hủy")).clicked();
                });
            });
        if confirm {
            if let Some(pending) = self.confirm_revert.take() {
                self.apply_revert(pending);
            }
        } else if cancel || dialog.should_close() {
            self.confirm_revert = None;
        }
    }

    fn apply_revert(&mut self, pending: PendingRevert) {
        let id = pending.chat;
        if self.runners.contains_key(&id) {
            self.set_diff_message(
                design::Feedback::Error,
                "Agent đang chạy. Hãy đợi lượt chạy xong rồi hoàn tác.".into(),
            );
            return;
        }
        let Some(selection) = self
            .selected_diff
            .as_ref()
            .filter(|selection| selection.chat == id && selection.turn == pending.turn)
        else {
            return;
        };
        let target = selection.file.to_string_lossy().into_owned();
        let selection_path = selection.current_path.clone().or_else(|| Some(selection.file.clone()));
        let Some(chat) = self.state.chats.iter_mut().find(|chat| chat.id == id) else {
            return;
        };
        let Some(root) = chat.directory.clone() else {
            return;
        };
        let Some(turn) = chat.turns.get_mut(pending.turn) else {
            return;
        };
        let index = file_diff::matching_file(&turn.changes, Some(&root), &target)
            .map(PathBuf::from)
            .and_then(|path| turn.changes.iter().position(|change| change.path == path));
        let (path, patch, from_turn) = match index {
            Some(index) => {
                let change = &mut turn.changes[index];
                (root.join(&change.path), &mut change.patch, true)
            }
            None => {
                let Some(selection) = self.selected_diff.as_mut() else {
                    return;
                };
                let Some(patch) = selection.current.as_mut() else {
                    return;
                };
                let path = selection_path.unwrap_or_default();
                let path = if path.is_absolute() { path } else { root.join(path) };
                (path, patch, false)
            }
        };
        let parsed = diff_view::parse(patch);
        let mut indices: Vec<usize> = match pending.hunk {
            Some(index) => vec![index],
            None => (0..parsed.hunks.len()).collect(),
        };
        // Bottom-up keeps the positions of earlier hunks valid.
        indices.sort_unstable_by(|a, b| b.cmp(a));
        let mut done = 0;
        let mut deleted = false;
        let mut error = None;
        for index in indices {
            let Some(hunk) = parsed.hunks.get(index) else {
                continue;
            };
            match diff_view::revert(&path, hunk) {
                Ok(outcome) => {
                    deleted |= outcome == diff_view::Reverted::Deleted;
                    diff_view::remove_hunk(patch, index);
                    done += 1;
                }
                Err(message) => {
                    error = Some(message);
                    break;
                }
            }
        }
        if from_turn && done > 0 {
            self.save();
        }
        let (kind, text) = match (error, done) {
            (Some(message), 0) => (design::Feedback::Error, message),
            (Some(message), done) => (
                design::Feedback::Error,
                format!("Đã hoàn tác {done} đoạn, dừng lại vì: {message}"),
            ),
            (None, _) if deleted => (design::Feedback::Success, "Đã hoàn tác và xoá tệp mới tạo.".into()),
            (None, 1) => (design::Feedback::Success, "Đã hoàn tác đoạn thay đổi.".into()),
            (None, done) => (design::Feedback::Success, format!("Đã hoàn tác {done} đoạn thay đổi.")),
        };
        self.set_diff_message(kind, text);
    }

    fn set_diff_message(&mut self, kind: design::Feedback, text: String) {
        if let Some(selection) = self.selected_diff.as_mut() {
            selection.message = Some((kind, text));
        }
    }

    fn send_queued_now(&mut self, id: u64, index: usize) {
        let Some(run) = self.runners.get(&id).filter(|run| !run.is_cancelling()) else {
            return;
        };
        let Some(queue) = self.state.pending.get_mut(&id) else {
            return;
        };
        let Some(message) = queue.get(index) else {
            return;
        };
        if message.attachments.iter().chain(&message.images).any(|path| !path.exists()) {
            self.notice = Some("Tin nhắn đang chờ có tệp đính kèm không còn mở được.".into());
            return;
        }

        if index != 0 {
            let message = queue.remove(index).expect("selected queued message");
            queue.push_front(message);
            if self.store_writable {
                if let Err(error) = store::save(&self.root, &self.state) {
                    let queue = self.state.pending.get_mut(&id).expect("pending chat");
                    let message = queue.pop_front().expect("selected queued message");
                    queue.insert(index, message);
                    self.notice = Some(format!("Không lưu được thứ tự hàng đợi. {error}"));
                    return;
                }
            }
        }
        self.notice = None;
        self.blocked_queue.remove(&id);
        // Dispatch will start the new turn once the worker has returned its last text and diff.
        run.cancel();
    }

    fn queued_messages(&mut self, ui: &mut egui::Ui, id: u64) {
        let running = self.runners.get(&id);
        let Some(queue) = self.state.pending.get_mut(&id) else {
            return;
        };
        let mut remove = None;
        let mut send_now = None;
        ui.horizontal(|ui| {
            ui.label(design::note(format!("{} tin nhắn đang chờ", queue.len())));
            if self.blocked_queue.contains(&id) && ui.add(design::quiet("Thử gửi lại")).clicked()
            {
                self.blocked_queue.remove(&id);
                ui.ctx().request_repaint();
            }
        });
        egui::ScrollArea::vertical()
            .id_salt(("queued", id))
            .max_height(110.0)
            .show(ui, |ui| {
                for (index, message) in queue.iter().enumerate() {
                    ui.horizontal(|ui| {
                        if design::icon_button(
                            ui,
                            design::Icon::Close,
                            "Bỏ tin nhắn đang chờ",
                            true,
                        )
                        .clicked()
                        {
                            remove = Some(index);
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if let Some(run) = running {
                                if ui
                                    .add_enabled(!run.is_cancelling(), design::quiet("Gửi ngay"))
                                    .on_hover_text("Dừng lượt hiện tại rồi gửi tin này.")
                                    .clicked()
                                {
                                    send_now = Some(index);
                                }
                            }
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.add(egui::Label::new(design::note(&message.prompt)).truncate())
                                    .on_hover_text(&message.prompt);
                            });
                        });
                    });
                }
            });
        if let Some(index) = remove {
            queue.remove(index);
            if queue.is_empty() {
                self.state.pending.remove(&id);
            }
            if index == 0 {
                self.blocked_queue.remove(&id);
            }
            self.save();
            ui.ctx().request_repaint();
        } else if let Some(index) = send_now {
            self.send_queued_now(id, index);
            ui.ctx().request_repaint();
        }
    }

    fn chat(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let palette = design::colors(ctx);
        egui::TopBottomPanel::top(scoped_id(ui.ctx(), "toolbar"))
            .frame(
                Frame::new()
                    .fill(palette.canvas)
                    .inner_margin(Margin::symmetric(16, 9)),
            )
            .show_separator_line(true)
            .show_inside(ui, |ui| self.header(ui, ctx));
        let Some(chat) = self.active() else {
            return;
        };
        let id = chat.id;
        let provider = chat.provider;
        let running = self.runners.contains_key(&id);
        let split = self.diff_panel(ui, id);
        // With the diff open, dock the conversation to the left edge.
        let docked = split.is_some();
        let column = if docked {
            Layout::top_down(Align::Min)
        } else {
            Layout::top_down(Align::Center)
        };
        egui::TopBottomPanel::bottom(scoped_id(ui.ctx(), "composer-panel"))
            .frame(Frame::new().fill(palette.canvas).inner_margin(Margin {
                left: 24,
                right: 24,
                top: 8,
                bottom: 18,
            }))
            .show_separator_line(false)
            .show_inside(ui, |ui| {
                ui.with_layout(column, |ui| {
                    let width = conversation_width(ui.available_width(), docked);
                    ui.set_width(width);
                    self.queued_messages(ui, id);
                    self.composer(ui, ctx, id, provider, running);
                });
            });

        let Some(chat) = self
            .state
            .chats
            .iter()
            .find(|chat| Some(chat.id) == self.state.active)
        else {
            return;
        };
        let height = ui.available_height().max(50.0);
        // Hide the conversation scrollbar while the pointer is at the divider
        // or dragging it, so only the resize cursor shows.
        let near_splitter = split.is_some_and(|(panel, _)| {
            ctx.is_being_dragged(scoped_id(ctx, "diff-splitter"))
                || ctx.pointer_latest_pos().is_some_and(|pointer| {
                    (panel.left() - 18.0..=panel.left() + 10.0).contains(&pointer.x)
                        && panel.y_range().contains(pointer.y)
                })
        });
        let mut earlier = false;
        let mut open_folder = false;
        let mut suggestion = None;
        let mut open_diff = None;
        let mut open_image = None;
        let heights = &mut self.turn_heights;
        egui::ScrollArea::vertical()
            .scroll_bar_visibility(if near_splitter {
                egui::scroll_area::ScrollBarVisibility::AlwaysHidden
            } else {
                egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded
            })
            .id_salt(scoped_id(ui.ctx(), id))
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_min_height(height);
                let margin = Margin::symmetric(24, 0);
                Frame::new().inner_margin(margin).show(ui, |ui| {
                    ui.with_layout(column, |ui| {
                        let width = conversation_width(ui.available_width(), docked);
                        ui.set_width(width);
                        if chat.turns.is_empty() {
                            ui.add_space(((height - 220.0) * 0.52).max(20.0));
                            design::mark(ui, &self.icon, 40.0);
                            ui.add_space(10.0);
                            ui.label(design::headline("Bạn muốn làm gì hôm nay?", 28.0));
                            ui.add_space(2.0);
                            let (hint, chips): (&str, &[(&str, &str)]) = if chat.directory.is_none()
                            {
                                (
                                    "Hỏi ngay, hoặc mở một thư mục để agent làm việc với code.",
                                    &[],
                                )
                            } else {
                                (
                                "Hỏi về code, tìm lỗi hoặc giao một thay đổi.",
                                &[
                                    (
                                        "Đọc cấu trúc dự án",
                                        "Đọc cấu trúc dự án và giải thích những thành phần chính.",
                                    ),
                                    (
                                        "Tìm lỗi",
                                        "Kiểm tra dự án và chỉ ra những lỗi đáng ưu tiên sửa.",
                                    ),
                                    (
                                        "Kiểm tra test",
                                        "Xem các bài test hiện có và đề xuất phần còn thiếu.",
                                    ),
                                ],
                            )
                            };
                            ui.label(RichText::new(hint).size(14.0).color(palette.muted));
                            ui.add_space(14.0);
                            if chips.is_empty() {
                                open_folder = ui
                                    .add(design::chip("Mở thư mục dự án"))
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .clicked();
                            } else {
                                let total: f32 = chips
                                    .iter()
                                    .map(|(label, _)| text_width(ui, label, 13.0) + 26.0)
                                    .sum::<f32>()
                                    + 8.0 * (chips.len() - 1) as f32;
                                ui.horizontal_wrapped(|ui| {
                                    if !docked && total < ui.available_width() {
                                        ui.add_space((ui.available_width() - total) / 2.0);
                                    }
                                    for (label, prompt) in chips {
                                        if ui
                                            .add(design::chip(*label))
                                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                                            .clicked()
                                        {
                                            suggestion = Some(*prompt);
                                        }
                                    }
                                });
                            }
                        } else {
                            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                                ui.add_space(20.0);
                                ui.spacing_mut().item_spacing.y = 0.0;
                                if chat.turns.len() > self.show_turns {
                                    ui.vertical_centered(|ui| {
                                        earlier =
                                            ui.add(design::chip("Xem các lượt trước")).clicked();
                                    });
                                    ui.add_space(16.0);
                                }
                                let width = ui.available_width();
                                let last = chat.turns.len().saturating_sub(1);
                                for (index, turn) in chat
                                    .turns
                                    .iter()
                                    .enumerate()
                                    .skip(chat.turns.len().saturating_sub(self.show_turns))
                                {
                                    // Off-screen turns reuse their measured height instead
                                    // of being laid out every frame.
                                    let key = (id, index);
                                    let top = ui.cursor().min;
                                    if index != last {
                                        if let Some(&(w, h)) = heights.get(&key) {
                                            let rect = egui::Rect::from_min_size(
                                                top,
                                                egui::vec2(width, h),
                                            );
                                            if (w - width).abs() < 0.5 && !ui.is_rect_visible(rect)
                                            {
                                                ui.allocate_space(egui::vec2(width, h));
                                                continue;
                                            }
                                        }
                                    }
                                    ui.push_id(index, |ui| {
                                        let (file, image) = turn_view(
                                            ui,
                                            turn.provider.unwrap_or(chat.provider),
                                            turn,
                                            running && index == last,
                                            chat.directory.as_deref(),
                                        );
                                        if let Some(file) = file {
                                            open_diff = Some((index, file));
                                        }
                                        if let Some(path) = image {
                                            open_image = Some((index, path));
                                        }
                                    });
                                    heights.insert(key, (width, ui.cursor().min.y - top.y));
                                }
                                ui.add_space(12.0);
                            });
                        }
                    });
                });
            });
        if let Some((panel, area)) = split {
            self.splitter(ui, panel, area);
        }
        if let Some((turn, (target, preview))) = open_diff {
            self.open_diff(ctx, id, turn, &target, preview);
            ctx.request_repaint();
        }
        if let Some((turn, path)) = open_image {
            self.image_preview = Some((ImageOwner::Sent { chat: id, turn }, pasted_image::Preview::open(ctx, path)));
            self.modal_owner = ctx.viewport_id();
        }
        if earlier {
            self.show_turns += 40;
        }
        if open_folder {
            self.open_folder(id, ctx);
        }
        if let Some(prompt) = suggestion {
            self.drafts.insert(id, prompt.into());
            let composer_id = scoped_id(ctx, ("composer", id));
            ui.memory_mut(|m| m.request_focus(composer_id));
        }
    }

    fn composer(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        id: u64,
        provider: Provider,
        running: bool,
    ) {
        let palette = design::colors(ctx);
        if let Some(status) = self.notice.as_deref() {
            if design::feedback(ui, design::Feedback::Info, status, true) {
                self.notice = None;
            }
            ui.add_space(6.0);
        }
        let field = scoped_id(ctx, ("composer", id));
        let focused = ui.memory(|memory| memory.has_focus(field));
        let mut send = false;
        if focused && self.image_preview.is_none() {
            ui.input_mut(|input| {
                let mut ime_event = false;
                for event in &input.events {
                    match event {
                        egui::Event::Ime(egui::ImeEvent::Preedit(text)) => {
                            self.composing_ime = !text.is_empty();
                            ime_event = true;
                        }
                        egui::Event::Ime(egui::ImeEvent::Commit(_) | egui::ImeEvent::Disabled) => {
                            self.composing_ime = false;
                            ime_event = true;
                        }
                        _ => {}
                    }
                }
                if !ime_event && !self.composing_ime {
                    input.events.retain(|event| match event {
                        egui::Event::Key {
                            key: egui::Key::Enter,
                            pressed: true,
                            modifiers,
                            repeat,
                            ..
                        } if modifiers.is_none()
                            || modifiers.matches_exact(egui::Modifiers::COMMAND) =>
                        {
                            send |= !repeat;
                            false
                        }
                        _ => true,
                    });
                }
            });
        } else {
            self.composing_ime = false;
        }
        let (directory, fresh) = self
            .active()
            .map(|chat| {
                (
                    chat.directory.clone(),
                    chat.turns.is_empty() && !self.state.pending.contains_key(&id),
                )
            })
            .unwrap_or_default();
        let profile = self
            .active()
            .map(|chat| chat.profile.clone())
            .unwrap_or_default();
        let busy = running
            || self.state.pending.contains_key(&id)
            || self
                .deleting
                .as_ref()
                .is_some_and(|(deleting, _)| *deleting == id);
        let mut pick = None;
        let mut open_project = false;
        let mut clear_project = false;
        let mut reveal_error: Option<String> = None;
        #[cfg(any(target_os = "macos", windows))]
        let mut paste_image = false;
        let mut open_image = None;
        let mut attach_trigger = None;
        let frame = design::panel(ctx)
            .corner_radius(16)
            .stroke(Stroke::new(
                1.0_f32,
                if focused {
                    palette.accent
                } else {
                    palette.border
                },
            ))
            .shadow(design::soft_shadow())
            .inner_margin(Margin {
                left: 14,
                right: 12,
                top: 10,
                bottom: 9,
            });
        let composer = frame.show(ui, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
            let paths = self.attachments.entry(id).or_default();
            if !paths.is_empty() {
                let mut remove = None;
                ui.horizontal_wrapped(|ui| {
                    for (index, path) in paths.iter().enumerate() {
                        let name = path
                            .file_name()
                            .unwrap_or(path.as_os_str())
                            .to_string_lossy();
                        if ui
                            .add(design::chip(format!("{name}   ×")))
                            .on_hover_text(format!("{}\nBấm để bỏ", path.display()))
                            .clicked()
                        {
                            remove = Some(index);
                        }
                    }
                });
                if let Some(index) = remove {
                    paths.remove(index);
                }
            }
            let images = self.images.entry(id).or_default();
            if !images.is_empty() {
                egui::ScrollArea::vertical()
                    .id_salt("draft-images")
                    .max_height(120.0)
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            for image in images.iter() {
                                let size = image.preview.size_vec2();
                                let scale = (48.0 / size.y).min(120.0 / size.x);
                                let response = ui.add(
                                    egui::Image::new((image.preview.id(), size * scale))
                                        .corner_radius(8)
                                        .sense(egui::Sense::click()),
                                );
                                response.widget_info(|| {
                                    egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Xem ảnh đính kèm")
                                });
                                if response
                                    .on_hover_text("Xem ảnh đính kèm")
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .clicked()
                                {
                                    open_image = Some(image.path.clone());
                                }
                            }
                        });
                    });
            }
            let importing = self
                .image_pending
                .as_ref()
                .is_some_and(|(pending, _)| *pending == id);
            if importing {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(12.0));
                    ui.label(design::note("Đang chuẩn bị ảnh…"));
                });
            }
            let draft = self.drafts.entry(id).or_default();
            let can_send = !importing
                && (!draft.trim().is_empty() || !paths.is_empty() || !images.is_empty());
            egui::ScrollArea::vertical()
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
                .id_salt("draft")
                .max_height(180.0)
                .show(ui, |ui| {
                    ui.add(
                        TextEdit::multiline(draft)
                            .return_key(egui::KeyboardShortcut::new(
                                egui::Modifiers::SHIFT,
                                egui::Key::Enter,
                            ))
                            .id(field)
                            .desired_rows(2)
                            .desired_width(f32::INFINITY)
                            .font(design::font(15.0))
                            .hint_text(
                                RichText::new(format!("Nhắn cho {}…", provider.label()))
                                    .size(15.0)
                                    .color(palette.faint),
                            )
                            .margin(Margin::symmetric(2, 4))
                            .frame(false),
                    );
                });
            design::divider(ui);
            let row = egui::vec2(ui.available_width(), CONTROL);
            ui.allocate_ui_with_layout(row, Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                if running {
                    if design::round_button(ui, design::Icon::Stop, true, "Dừng").clicked() {
                        if let Some(run) = self.runners.get(&id) {
                            run.cancel();
                        }
                    }
                }
                if design::round_button(
                    ui,
                    design::Icon::Send,
                    can_send,
                    if running { "Xếp hàng · Enter" } else { "Gửi · Enter   Xuống dòng · Shift+Enter" },
                )
                .clicked()
                {
                    send = true;
                }
                let tools = egui::vec2(ui.available_width(), CONTROL);
                ui.allocate_ui_with_layout(tools, Layout::left_to_right(Align::Center), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let trigger = ui.add_enabled_ui(self.picking.is_none(), |ui| {
                            design::icon_button(ui, design::Icon::Plus, "Thêm tệp và thư mục", self.picking.is_none())
                        }).inner;
                        attach_trigger = Some(trigger);
                        let project = match &directory {
                            Some(path) => path
                                .file_name()
                                .unwrap_or(path.as_os_str())
                                .to_string_lossy()
                                .chars()
                                .take(28)
                                .collect::<String>(),
                            None => "Chọn thư mục dự án".into(),
                        };
                        let tip = match (&directory, fresh) {
                            (Some(path), true) => format!("{}\nBấm để đổi thư mục · Chuột phải để bỏ thư mục", path.display()),
                            (Some(path), false) => format!("{}\nBấm để mở dự án khác trong chat mới · Chuột phải để bỏ thư mục", path.display()),
                            (None, true) => "Agent đang dùng thư mục riêng của chat.\nBấm để chọn thư mục dự án.".into(),
                            (None, false) => "Agent đang dùng thư mục riêng của chat.\nBấm để mở dự án trong chat mới.".into(),
                        };
                        let chip = folder_chip(ui, &project, directory.is_some()).on_hover_text(tip);
                        if chip.clicked() {
                            open_project = true;
                        }
                        if directory.is_some() {
                            chip.context_menu(|ui| {
                                ui.set_min_width(200.0);
                                if ui
                                    .add_enabled(self.picking.is_none(), design::quiet("Đổi thư mục…"))
                                    .clicked()
                                {
                                    open_project = true;
                                    ui.close();
                                }
                                let reveal = if cfg!(target_os = "macos") {
                                    "Mở trong Finder"
                                } else {
                                    "Mở trong File Explorer"
                                };
                                if ui.add(design::quiet(reveal)).clicked() {
                                    if let Some(path) = &directory {
                                        if let Err(error) = platform::open(path) {
                                            reveal_error = Some(error.to_string());
                                        }
                                    }
                                    ui.close();
                                }
                                ui.separator();
                                if ui
                                    .add_enabled(
                                        !busy,
                                        egui::Button::new(
                                            RichText::new(if fresh {
                                                "Bỏ thư mục"
                                            } else {
                                                "Bỏ thư mục (mở chat mới)"
                                            })
                                            .size(13.0)
                                            .color(palette.accent),
                                        )
                                        .frame_when_inactive(false)
                                        .min_size(egui::vec2(0.0, 28.0)),
                                    )
                                    .clicked()
                                {
                                    clear_project = true;
                                    ui.close();
                                }
                            });
                        }
                        self.model_picker(ui, ctx, provider, &profile, busy);
                    });
                });
            });
        });
        if let Some(trigger) = attach_trigger.filter(|response| response.enabled() && self.picking.is_none()) {
            let rect = composer.response.rect;
            let popup_frame = design::panel(ctx)
                .corner_radius(13)
                .inner_margin(Margin::same(6))
                .shadow(design::soft_shadow());
            egui::Popup::menu(&trigger)
                .anchor(rect)
                .align(egui::RectAlign::TOP_START)
                .gap(8.0)
                .width(rect.width())
                .frame(popup_frame)
                .show(|ui| {
                    ui.set_width((rect.width() - 14.0).max(0.0));
                    ui.spacing_mut().item_spacing.y = 2.0;
                    for (icon, text, kind) in [
                        (design::Icon::File, "Đính kèm tệp", run::Picker::File),
                        (design::Icon::Folder, "Đính kèm thư mục", run::Picker::Folder),
                    ] {
                        if design::nav_row(ui, icon, text, false).clicked() {
                            pick = Some(kind);
                            ui.close();
                        }
                    }
                    #[cfg(any(target_os = "macos", windows))]
                    if design::nav_row(ui, design::Icon::Image, "Dán ảnh", false).clicked() {
                        paste_image = true;
                        ui.close();
                    }
                    ui.add_space(3.0);
                    design::divider(ui);
                    ui.add_space(3.0);
                    if design::nav_row(ui, design::Icon::Project, "Mở thư mục dự án", false).clicked() {
                        pick = Some(run::Picker::Project);
                        ui.close();
                    }
                });
        }
        if let Some(path) = open_image {
            self.image_preview = Some((ImageOwner::Draft(id), pasted_image::Preview::open(ctx, path)));
            self.modal_owner = ctx.viewport_id();
        }
        if open_project {
            self.open_folder(id, ctx);
        }
        if clear_project {
            self.clear_folder(id, ctx);
        }
        if let Some(error) = reveal_error {
            self.notice = Some(error);
        }
        if let Some(kind) = pick {
            self.pick_path(id, kind, ctx);
        }
        #[cfg(any(target_os = "macos", windows))]
        if paste_image && !self.paste_image(ctx, id) {
            self.notice = Some("Clipboard chưa có ảnh. Hãy sao chép ảnh rồi thử lại.".into());
        }
        if send {
            self.send(ctx, id);
        }
    }

    fn account_name(&self, provider: Provider, profile: &str) -> String {
        self.state
            .account_email(provider, profile)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if profile.is_empty() {
                    provider.account().into()
                } else {
                    profile.into()
                }
            })
    }

    fn account_status(&self, provider: Provider, profile: &str) -> (&'static str, bool) {
        if provider.builtin() {
            return ("Sẵn sàng, không cần đăng nhập", true);
        }
        if self
            .auth_job
            .as_ref()
            .is_some_and(|job| job.provider == provider && job.profile == profile)
        {
            return ("Đang xác thực…", false);
        }
        match self.catalogs.get(&(provider, profile.to_owned())) {
            Some(CatalogState::Ready(catalog)) => match catalog.signed_in {
                Some(false) => ("Đã đăng xuất", false),
                Some(true) => ("Đã đăng nhập", true),
                None if catalog.email.is_some() => ("Đã đăng nhập", true),
                None => ("Chưa xác minh đăng nhập", false),
            },
            Some(CatalogState::Loading(_)) => ("Đang kiểm tra…", false),
            Some(CatalogState::Failed(_)) => ("Chưa xác minh được", false),
            None if self.state.account_email(provider, profile).is_some() => {
                ("Hồ sơ đã lưu", false)
            }
            None => ("Chưa xác minh", false),
        }
    }

    fn accounts(&mut self, ctx: &egui::Context) {
        let palette = design::colors(ctx);
        if !self.account_panel {
            return;
        }
        let mut close = false;
        let dialog = egui::Modal::new(egui::Id::new("accounts"))
            .frame(design::dialog(ctx))
            .backdrop_color(design::backdrop())
            .show(ctx, |ui| {
                ui.set_width(508.0);
                ui.horizontal(|ui| {
                    ui.label(design::headline("Tài khoản", 22.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        close = ui.add(design::quiet("Đóng")).clicked();
                    });
                });
                ui.add_space(3.0);
                ui.add_space(6.0);
                let options: Vec<(Provider, &str)> =
                    Provider::ALL.iter().map(|p| (*p, p.label())).collect();
                if let Some(option) = design::segmented(ui, &options, self.account_provider, true) {
                    self.account_provider = option;
                    self.confirm_account_removal = None;
                    self.auth_feedback = None;
                }
                let p = self.account_provider;
                let ready = self.installed[p as usize];
                let active_id = self.state.active;
                let active = self
                    .active()
                    .filter(|chat| chat.provider == p)
                    .map(|chat| chat.profile.clone());
                let busy = self
                    .state
                    .chats
                    .iter()
                    .any(|chat| chat.provider == p && self.runners.contains_key(&chat.id));
                let enabled =
                    ready && !busy && self.auth_job.is_none() && self.engine_install.is_none();
                let mut remove_profile = None;
                let mut authorize = None;
                let mut use_profile = None;
                let cli_help = if ready {
                    "Cài đặt agent"
                } else {
                    "Trợ giúp"
                };
                if ready
                    && self.auth_job.is_none()
                    && !self.catalogs.iter().any(|((provider, _), state)| {
                        *provider == p && matches!(state, CatalogState::Loading(_))
                    })
                {
                    let next = std::iter::once("")
                        .chain(
                            self.state
                                .profiles
                                .iter()
                                .filter(|(provider, _)| *provider == p)
                                .map(|(_, alias)| alias.as_str()),
                        )
                        .find(|&alias| !self.catalogs.contains_key(&(p, alias.to_owned())))
                        .map(str::to_owned);
                    if let Some(alias) = next {
                        self.load_catalog(ctx, p, alias, false);
                    }
                }

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(design::headline(p.account(), 15.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if p.builtin() {
                            if ui.add(design::quiet("Tìm hiểu Kilo Gateway")).clicked() {
                                let _ = platform::open(p.docs());
                            }
                            return;
                        }
                        ui.menu_button(cli_help, |ui| {
                            if ui.button("Hướng dẫn cài").clicked() {
                                let _ = platform::open(p.docs());
                                ui.close();
                            }
                            if ui.button("Quét lại agent").clicked() {
                                self.installed = Provider::ALL.map(|p| p.find().is_some());
                                self.catalogs.retain(|(provider, _), _| *provider != p);
                                ui.close();
                            }
                        });
                    });
                });
                if !ready {
                    if engines::supported(p) {
                        ui.label(design::note(
                            "Tải agent chính thức một lần để dùng trong Map AI.",
                        ));
                        if ui
                            .add_enabled(
                                self.engine_install.is_none() && self.auth_job.is_none(),
                                design::primary(ctx, "Cài và đăng nhập"),
                            )
                            .clicked()
                        {
                            self.install_engine(ctx, p);
                        }
                    } else {
                        design::feedback(
                            ui,
                            design::Feedback::Info,
                            "Chưa tìm thấy agent trên máy.",
                            false,
                        );
                    }
                }

                if p.builtin() {
                    ui.add_space(4.0);
                    design::connection(ui, "Sẵn sàng, không cần đăng nhập", true);
                    ui.add_space(4.0);
                    design::feedback(ui, design::Feedback::Info, crate::free::PRIVACY, false);
                    ui.add_space(4.0);
                    ui.label(design::note(
                        "Chọn \"Miễn phí\" khi tạo chat mới. Model tự động chuyển sang model miễn phí khác khi một model bị quá tải.",
                    ));
                }
                let mut open_antigravity = false;
                let mut analyze = None;
                let profiles = std::iter::once("").chain(
                    self.state
                        .profiles
                        .iter()
                        .filter(|(provider, _)| *provider == p)
                        .map(|(_, profile)| profile.as_str()),
                );
                egui::ScrollArea::vertical()
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .id_salt("saved-accounts")
                    .max_height((ctx.screen_rect().height() - 300.0).clamp(180.0, 420.0))
                    .show(ui, |ui| {
                        for profile in profiles.filter(|_| ready && !p.builtin()) {
                            let name = self.account_name(p, profile);
                            let (status, connected) = self.account_status(p, profile);
                            let selected = active.as_deref() == Some(profile);
                            let label = if profile.is_empty() {
                                "Hồ sơ mặc định"
                            } else {
                                profile
                            };
                            let detail = label.to_owned();
                            let status = if selected && connected { "Đang hoạt động" } else { status };
                            let can_switch = connected && !selected && active_id.is_some() && enabled;
                            let card = Frame::new()
                                .fill(if selected && connected { palette.selected } else { palette.side })
                                .stroke(Stroke::new(1.0_f32, palette.border))
                                .corner_radius(13)
                                .inner_margin(Margin::symmetric(13, 9))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.allocate_ui_with_layout(
                                            egui::vec2(234.0, 0.0),
                                            Layout::top_down(Align::Min),
                                            |ui| {
                                                ui.spacing_mut().item_spacing.y = 3.0;
                                                if can_switch {
                                                    if ui.add(egui::Button::new(design::headline(&name, 14.0))
                                                        .frame(false).truncate())
                                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                                        .on_hover_text("Chuyển sang tài khoản này").clicked() {
                                                        use_profile = Some(profile.to_owned());
                                                    }
                                                } else {
                                                    ui.add(egui::Label::new(design::headline(&name, 14.0)).truncate())
                                                        .on_hover_text(&name);
                                                }
                                                ui.label(design::note(detail));
                                                design::connection(ui, status, connected);
                                            },
                                        );
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                if usage_devices::supported(p) && connected {
                                                    let email = self.state.account_email(p, profile);
                                                    if ui.add_enabled(email.is_some(), design::quiet("Phân tích"))
                                                        .on_disabled_hover_text("Tài khoản chưa trả về email để gắn thống kê.")
                                                        .clicked()
                                                    {
                                                        if let Some(email) = email {
                                                            analyze = Some((profile.to_owned(), email.to_owned()));
                                                        }
                                                    }
                                                }
                                                if p == Provider::Antigravity {
                                                    if connected && !profile.is_empty() {
                                                        // agy has no sign-out; remove via right-click.
                                                    } else if connected {
                                                        if ui
                                                            .add_enabled(
                                                                enabled,
                                                                design::secondary(
                                                                    "Đổi trong Antigravity",
                                                                ),
                                                            )
                                                            .clicked()
                                                        {
                                                            open_antigravity = true;
                                                        }
                                                    } else if ui
                                                        .add_enabled(
                                                            enabled,
                                                            design::secondary("Đăng nhập Google"),
                                                        )
                                                        .clicked()
                                                    {
                                                        authorize =
                                                            Some((profile.to_owned(), false));
                                                    }
                                                } else if connected {
                                                    if ui
                                                        .add_enabled(
                                                            enabled,
                                                            design::quiet("Đăng xuất"),
                                                        )
                                                        .clicked()
                                                    {
                                                        authorize =
                                                            Some((profile.to_owned(), true));
                                                    }
                                                } else {
                                                    if ui
                                                        .add_enabled(
                                                            enabled,
                                                            design::secondary("Đăng nhập"),
                                                        )
                                                        .clicked()
                                                    {
                                                        authorize =
                                                            Some((profile.to_owned(), false));
                                                    }
                                                }
                                            },
                                        );
                                    });
                                });
                            if !profile.is_empty() || (p != Provider::Antigravity && (connected || self.state.account_email(p, profile).is_some())) {
                                let right_clicked = ui.input(|input| {
                                    input.pointer.button_clicked(egui::PointerButton::Secondary)
                                        && input.pointer.interact_pos().is_some_and(|point| card.response.interact_rect.contains(point))
                                });
                                egui::Popup::context_menu(&card.response)
                                    .open_memory(right_clicked.then_some(egui::SetOpenCommand::Bool(true)))
                                    .show(|ui| {
                                        if ui.add_enabled(enabled && self.store_writable, design::quiet("Xóa tài khoản…")).clicked() {
                                            remove_profile = Some(profile.to_owned());
                                            ui.close();
                                        }
                                    });
                            }
                            ui.add_space(2.0);
                        }
                    });
                if let Some((profile, email)) = analyze {
                    self.usage_devices.open(p, &profile, &email);
                    self.modal_owner = ctx.viewport_id();
                }
                if let Some(profile) = remove_profile {
                    self.confirm_account_removal = Some((p, profile));
                }
                if let Some((provider, profile)) = self.confirm_account_removal.clone() {
                    let name = self.account_name(provider, &profile);
                    design::feedback(ui, design::Feedback::Info,
                        &format!("Xóa hồ sơ {name} khỏi Map AI? Lịch sử chat vẫn được giữ."), false);
                    ui.horizontal(|ui| {
                        if ui.add(design::quiet("Hủy")).clicked() {
                            self.confirm_account_removal = None;
                        }
                        if ui.add_enabled(enabled && self.store_writable, design::primary(ctx, "Xóa hồ sơ")).clicked() {
                            self.confirm_account_removal = None;
                            let known_signed_out = matches!(self.catalogs.get(&(provider, profile.clone())),
                                Some(CatalogState::Ready(catalog)) if catalog.signed_in == Some(false));
                            if known_signed_out || provider == Provider::Antigravity {
                                self.forget_account(ctx, provider, &profile);
                            } else {
                                self.authorize(ctx, provider, profile, true);
                                if let Some(job) = &mut self.auth_job { job.forget = true; }
                            }
                        }
                    });
                }
                if open_antigravity {
                    self.auth_feedback = Some(
                        match open_antigravity_app() {
                            Ok(_) => (
                                design::Feedback::Info,
                                "Đổi tài khoản trong Antigravity rồi bấm Quét lại agent.".into(),
                            ),
                            Err(error) => (design::Feedback::Error, error.to_string()),
                        },
                    );
                }
                if let (Some(id), Some(profile)) = (active_id, use_profile) {
                    self.select_account(ctx, id, p, profile);
                    close = true;
                }
                if let Some((profile, logout)) = authorize {
                    self.authorize(ctx, p, profile, logout);
                }

                if p.profile_env().is_some() {
                    ui.add_space(5.0);
                    design::divider(ui);
                    ui.label(design::headline("Thêm tài khoản", 14.0));
                    ui.horizontal(|ui| {
                        let field = ui.add_enabled(
                            enabled,
                            TextEdit::singleline(&mut self.new_profile)
                                .margin(Margin::symmetric(12, 8))
                                .desired_width(242.0)
                                .hint_text("Tên hồ sơ (không bắt buộc)"),
                        );
                        let submit = ui
                            .add_enabled(enabled, design::primary(ctx, "Thêm và đăng nhập"))
                            .clicked()
                            || (enabled
                                && field.lost_focus()
                                && ui.input(|input| input.key_pressed(egui::Key::Enter)));
                        if submit {
                            let taken = |alias: &str| {
                                self.state.profiles.iter().any(|(provider, name)| {
                                    *provider == p && name.eq_ignore_ascii_case(alias)
                                })
                            };
                            let preferred = self.new_profile.trim();
                            let alias = if preferred.is_empty() {
                                (1..)
                                    .map(|n| format!("tai-khoan-{n}"))
                                    .find(|name| {
                                        !taken(name) && !p.profile_path(&self.root, name).exists()
                                    })
                                    .expect("available profile name")
                            } else {
                                preferred.to_owned()
                            };
                            let result = if taken(&alias) {
                                Err(std::io::Error::other(
                                    "Tên này đã có. Chọn hồ sơ ở danh sách phía trên.",
                                ))
                            } else {
                                p.config(&self.root, &alias).map(|_| ())
                            };
                            match result {
                                Ok(()) => {
                                    self.state.profiles.push((p, alias.clone()));
                                    self.new_profile.clear();
                                    self.save();
                                    self.authorize(ctx, p, alias, false);
                                }
                                Err(error) => {
                                    self.auth_feedback =
                                        Some((design::Feedback::Error, error.to_string()))
                                }
                            }
                        }
                    });
                }
                if let Some((provider, _)) = &self.engine_install {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(design::note(format!("Đang tải {}…", provider.label())));
                    });
                } else if let Some(job) = &self.auth_job {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(design::note(if job.logout {
                            "Đang đăng xuất…"
                        } else {
                            "Hoàn tất đăng nhập trong trình duyệt."
                        }));
                        if !job.logout && ui.add(design::quiet("Hủy")).clicked() {
                            job.stop.store(true, Ordering::Release);
                        }
                    });
                    if job.provider == Provider::Claude && !job.logout {
                        ui.horizontal(|ui| {
                            let field = ui.add(
                                TextEdit::singleline(&mut self.auth_code)
                                    .password(true)
                                    .char_limit(4096)
                                    .desired_width(275.0)
                                    .hint_text("Dán mã nếu trang Claude hiển thị mã"),
                            );
                            let submit = ui
                                .add_enabled(
                                    !self.auth_code.trim().is_empty(),
                                    design::secondary("Xác nhận mã"),
                                )
                                .clicked()
                                || (field.lost_focus()
                                    && ui.input(|input| input.key_pressed(egui::Key::Enter)));
                            if submit && !self.auth_code.trim().is_empty() {
                                let code = self.auth_code.trim().to_owned();
                                if !code.contains(['\r', '\n']) {
                                    let _ = job.codes.send(code);
                                    self.auth_code.clear();
                                }
                            }
                        });
                    }
                } else if let Some((kind, message)) = &self.auth_feedback {
                    design::feedback(ui, *kind, message, false);
                }
            });
        if close || dialog.should_close() {
            self.account_panel = false;
            self.confirm_account_removal = None;
            self.auth_feedback = None;
        }
    }

    fn render_window(&mut self, ctx: &egui::Context, busy: bool) {
        let vp = ctx.viewport_id();
        if ctx.input(|i| i.focused) {
            self.last_focused = vp;
        }
        // ⌘1 … ⌘4 (Ctrl on Windows) switch between chat, database, SSH and API;
        // ⌘⇧N / Ctrl+Shift+N opens a new window.
        if ctx.input_mut(|i| {
            i.consume_key(
                egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                egui::Key::N,
            )
        }) {
            self.pending_window_actions.push(WindowAction::OpenSmart);
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Num1)) {
            self.switch_current_mode(Mode::Chat, ctx);
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Num2)) {
            self.switch_current_mode(Mode::Db, ctx);
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Num3)) {
            self.switch_current_mode(Mode::Ssh, ctx);
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Num4)) {
            self.switch_current_mode(Mode::Api, ctx);
        }
        // Secondary windows bypass eframe::App::raw_input_hook, so handle image paste here.
        #[cfg(any(target_os = "macos", windows))]
        if vp != egui::ViewportId::ROOT
            && self.mode == Mode::Chat
            && self.image_preview.is_none()
            && !self.account_panel
            && self.settings_section.is_none()
            && !self.usage.is_open()
            && !self.usage_devices.is_open()
            && self.rename.is_none()
            && self.confirm_delete.is_none()
            && self.confirm_revert.is_none()
            && !self.updater.visible
            && self.picking.is_none()
        {
            if let Some(id) = self.state.active {
                let composer = scoped_id(ctx, ("composer", id));
                let has_paste = ctx.input(|i| {
                    i.focused
                        && i.events
                            .iter()
                            .any(|e| matches!(e, egui::Event::Paste(_)))
                });
                if has_paste && ctx.memory(|m| m.has_focus(composer)) {
                    #[cfg(target_os = "macos")]
                    let attached_paths = self.paste_file_paths(id);
                    #[cfg(windows)]
                    let attached_paths = false;
                    if attached_paths || self.paste_image(ctx, id) {
                        ctx.input_mut(|i| {
                            i.events
                                .retain(|e| !matches!(e, egui::Event::Paste(_)));
                        });
                    }
                }
            }
        }
        let palette = design::colors(ctx);
        egui::CentralPanel::default()
            .frame(Frame::new().fill(palette.canvas))
            .show(ctx, |ui| {
                self.rail(ui);
                match self.mode {
                    Mode::Chat => {
                        self.sidebar(ui);
                        self.chat(ui, ctx);
                    }
                    Mode::Ssh => {
                        self.ssh_sidebar(ui, ctx);
                        if let Some(ssh) = self.ssh.as_mut() {
                            ssh.show(ui, ctx);
                        }
                    }
                    Mode::Db => {
                        self.db_sidebar(ui);
                        if let (Some(db), Some(ssh)) = (self.db.as_mut(), self.ssh.as_mut()) {
                            db.show(ui, ctx, ssh);
                        }
                    }
                    Mode::Api => {
                        self.api_sidebar(ui);
                        if let Some(api) = self.api.as_mut() {
                            api.show(ui, ctx);
                        }
                    }
                }
            });
        if vp == self.modal_owner {
            self.accounts(ctx);
            self.usage_devices.show(&self.root, ctx);
            self.settings(ctx, busy);
            self.rename_dialog(ctx);
            self.delete_dialog(ctx);
            self.revert_dialog(ctx);
            self.show_image_preview(ctx);
        }
        let updater_vp = if self.viewport_open(self.last_focused) {
            self.last_focused
        } else {
            egui::ViewportId::ROOT
        };
        if vp == updater_vp {
            self.updater.show(&self.root, ctx, &self.icon, busy);
        }
        if let Some(hub) = &self.tools {
            let target_vp = hub
                .questions()
                .first()
                .and_then(|q| self.window_showing_chat(q.chat))
                .unwrap_or(updater_vp);
            if vp == target_vp {
                let chats = &self.state.chats;
                tools::ui::show(ctx, hub, |id| {
                    chats
                        .iter()
                        .find(|chat| chat.id == id)
                        .map(|chat| chat.title.clone())
                });
            }
        }
    }
}

impl eframe::App for MapAi {
    #[cfg(any(target_os = "macos", windows))]
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        // Dev builds only: scripted pointer input for screenshots,
        // MAPAI_POINTER="frame:x:y:action;…" (action = move | click | right | down | up).
        #[cfg(debug_assertions)]
        if let Ok(script) = std::env::var("MAPAI_POINTER") {
            let frame = ctx.cumulative_frame_nr();
            for step in script.split(';') {
                let parts: Vec<&str> = step.split(':').collect();
                if parts.len() != 4 || parts[0].parse::<u64>().ok() != Some(frame) {
                    continue;
                }
                // "frame:key:cmd+shift:L" presses a key with modifiers.
                if parts[1] == "key" {
                    let mut modifiers = egui::Modifiers::NONE;
                    for m in parts[2].split('+') {
                        match m {
                            "cmd" => modifiers = modifiers | egui::Modifiers::COMMAND,
                            "shift" => modifiers = modifiers | egui::Modifiers::SHIFT,
                            "alt" => modifiers = modifiers | egui::Modifiers::ALT,
                            "ctrl" => modifiers = modifiers | egui::Modifiers::CTRL,
                            _ => {}
                        }
                    }
                    if cfg!(target_os = "macos") && modifiers.command {
                        modifiers.mac_cmd = true;
                    }
                    if let Some(key) = egui::Key::from_name(parts[3]) {
                        input.events.push(egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers });
                    } else {
                        input.events.push(egui::Event::Text(parts[3].to_owned()));
                    }
                    continue;
                }
                let (Ok(x), Ok(y)) = (parts[1].parse::<f32>(), parts[2].parse::<f32>()) else { continue };
                let pos = egui::pos2(x, y);
                input.events.push(egui::Event::PointerMoved(pos));
                let button = match parts[3] {
                    "click" => Some(egui::PointerButton::Primary),
                    "right" => Some(egui::PointerButton::Secondary),
                    _ => None,
                };
                if matches!(parts[3], "down" | "up") {
                    let pressed = parts[3] == "down";
                    input.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
                }
                if let Some(button) = button {
                    for pressed in [true, false] {
                        input.events.push(egui::Event::PointerButton { pos, button, pressed, modifiers: egui::Modifiers::NONE });
                    }
                }
            }
        }
        let is_paste = |event: &egui::Event| matches!(event, egui::Event::Paste(_));
        if !input.events.iter().any(is_paste) {
            return;
        }
        let focused = input.focused;
        #[cfg(windows)]
        let focused = focused && platform::owns_foreground_window();
        if !focused {
            input.events.retain(|event| !is_paste(event));
            return;
        }
        if self.mode != Mode::Chat
            || self.image_preview.is_some()
            || self.account_panel
            || self.settings_section.is_some()
            || self.usage.is_open()
            || self.usage_devices.is_open()
            || self.rename.is_some()
            || self.confirm_delete.is_some()
            || self.confirm_revert.is_some()
            || self.updater.visible
            || self.picking.is_some()
        {
            return;
        }
        let Some(id) = self.state.active else {
            return;
        };
        if !ctx.memory(|memory| memory.has_focus(egui::Id::new(("composer", id)))) {
            return;
        }
        #[cfg(target_os = "macos")]
        let attached_paths = self.paste_file_paths(id);
        #[cfg(windows)]
        let attached_paths = false;
        if attached_paths || self.paste_image(ctx, id) {
            input
                .events
                .retain(|event| !is_paste(event));
        }
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.panel_fill.to_normalized_gamma_f32()
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(db) = self.db.as_mut() {
            db.save_session();
        }
        if let Some(api) = self.api.as_mut() {
            api.save();
        }
        self.remember_mode();
        if let Some(ssh) = self.ssh.as_mut() {
            ssh.shutdown();
        }
        acp::shutdown();
        run::drop_spare();
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if ctx.input(|i| i.viewport().close_requested()) {
            self.promote_first_secondary(ctx);
        }
        if !self.viewport_open(self.modal_owner) {
            self.modal_owner = egui::ViewportId::ROOT;
        }
        if !self.viewport_open(self.last_focused) {
            self.last_focused = egui::ViewportId::ROOT;
        }
        // Workspaces keep running in the background; drain their events if no window renders them.
        if !self.is_mode_open(Mode::Ssh) {
            if let Some(ssh) = self.ssh.as_mut() {
                ssh.poll(ctx);
            }
        }
        if !self.is_mode_open(Mode::Db) {
            if let (Some(db), Some(ssh)) = (self.db.as_mut(), self.ssh.as_mut()) {
                db.poll(ssh);
            }
        }
        if let Some(api) = self.api.as_mut() {
            api.poll(ctx);
        }
        debug_screenshot(ctx);
        self.remote_commands(ctx);
        self.poll(ctx);
        self.dispatch_queue(ctx);
        self.prewarm(ctx);
        let busy = !self.runners.is_empty()
            || self.picking.is_some()
            || self.deleting.is_some()
            || self.image_pending.is_some()
            || self.auth_job.is_some()
            || self.engine_install.is_some();
        let can_install = !busy
            && !self.account_panel
            && self.image_preview.is_none()
            && !self.usage.is_open()
            && !self.usage_devices.is_open()
            && self.confirm_delete.is_none()
            && self.rename.is_none();
        self.updater.poll(
            &self.root,
            ctx,
            can_install && self.settings_section.is_none(),
            can_install,
        );

        // Render the root window.
        self.render_window(ctx, busy);
        // Saved as soon as it changes, so a crash or forced exit still
        // reopens the same screen.
        self.remember_mode();
        let root_title = self.window_title(self.mode, self.state.active);
        if root_title != self.last_root_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(root_title.clone()));
            self.last_root_title = root_title;
        }

        // Render every open secondary OS window, sharing the same live app state.
        let count = self.windows.len();
        let mut kept = Vec::with_capacity(count);
        for _ in 0..count {
            let mut win = self.windows.remove(0);
            if win
                .active_chat
                .is_none_or(|id| !self.state.chats.iter().any(|c| c.id == id))
            {
                win.active_chat = self.state.active;
            }
            let vp = win.viewport_id();
            let title = self.window_title(win.mode, win.active_chat);
            let builder = egui::ViewportBuilder::default()
                .with_title(title)
                .with_inner_size([1080.0, 740.0])
                .with_min_inner_size([760.0, 550.0])
                .with_icon(Arc::clone(&self.window_icon));
            let mut closed = false;

            self.root_stashed = Some((self.mode, self.state.active));
            self.rendering_vp = Some(vp);
            std::mem::swap(&mut self.mode, &mut win.mode);
            std::mem::swap(&mut self.state.active, &mut win.active_chat);
            std::mem::swap(&mut self.show_turns, &mut win.show_turns);
            std::mem::swap(&mut self.selected_diff, &mut win.selected_diff);
            std::mem::swap(&mut self.diff_ratio, &mut win.diff_ratio);

            ctx.show_viewport_immediate(vp, builder, |child_ctx, _class| {
                if child_ctx.input(|i| i.viewport().close_requested()) {
                    closed = true;
                    return;
                }
                self.render_window(child_ctx, busy);
            });

            std::mem::swap(&mut self.mode, &mut win.mode);
            std::mem::swap(&mut self.state.active, &mut win.active_chat);
            std::mem::swap(&mut self.show_turns, &mut win.show_turns);
            std::mem::swap(&mut self.selected_diff, &mut win.selected_diff);
            std::mem::swap(&mut self.diff_ratio, &mut win.diff_ratio);
            self.rendering_vp = None;
            self.root_stashed = None;

            if closed {
                if self.modal_owner == vp {
                    self.modal_owner = egui::ViewportId::ROOT;
                }
                if self.last_focused == vp {
                    self.last_focused = egui::ViewportId::ROOT;
                }
            } else {
                kept.push(win);
            }
        }
        self.windows = kept;
        self.apply_window_actions(ctx);
        self.remote_sync();
    }
}

fn splitter_stroke(palette: &design::Palette, active: bool) -> Stroke {
    if active {
        Stroke::new(2.0_f32, palette.accent.gamma_multiply(0.7))
    } else {
        Stroke::new(1.0_f32, palette.border)
    }
}

fn diff_width(total: f32, requested: f32) -> f32 {
    let min = 300.0_f32.min(total * 0.5);
    let max = total - 320.0_f32.min(total * 0.5);
    requested.clamp(min, max)
}

fn conversation_width(available: f32, docked: bool) -> f32 {
    if docked {
        available
    } else {
        available.min(design::READING_WIDTH)
    }
}

fn effort_label(effort: &str) -> &str {
    match effort {
        "none" | "off" => "Tắt",
        "minimal" => "Tối thiểu",
        "low" => "Thấp",
        "medium" => "Vừa",
        "high" => "Cao",
        "xhigh" => "Rất cao",
        "max" => "Tối đa",
        "ultra" => "Ultra",
        _ => effort,
    }
}

fn append(answer: &mut String, part: &str) {
    let limit = MAX_ANSWER_BYTES
        .saturating_sub(answer.len())
        .min(part.len());
    let mut end = limit;
    while !part.is_char_boundary(end) {
        end -= 1;
    }
    answer.push_str(&part[..end]);
}

fn text_width(ui: &egui::Ui, text: &str, size: f32) -> f32 {
    ui.fonts(|fonts| {
        fonts
            .layout_no_wrap(text.to_owned(), design::font(size), Color32::BLACK)
            .size()
            .x
    })
}

/// Frameless combo boxes for the composer toolbar.
fn flat_controls(ui: &mut egui::Ui) {
    let visuals = &mut ui.visuals_mut().widgets;
    visuals.inactive.bg_stroke = Stroke::NONE;
    visuals.inactive.weak_bg_fill = Color32::TRANSPARENT;
    visuals.inactive.bg_fill = Color32::TRANSPARENT;
    visuals.hovered.bg_stroke = Stroke::NONE;
    visuals.active.bg_stroke = Stroke::NONE;
    visuals.open.bg_stroke = Stroke::NONE;
    ui.spacing_mut().button_padding = egui::vec2(8.0, 4.0);
    ui.spacing_mut().interact_size.y = 28.0;
}

fn folder_chip(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let palette = design::colors(ui.ctx());
    let color = if active { palette.ink } else { palette.muted };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), design::medium_font(13.0), color);
    let size = egui::vec2(galley.size().x + 34.0, 28.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
    if response.hovered() || response.has_focus() {
        ui.painter()
            .rect_filled(rect, design::RADIUS, palette.hover);
    }
    design::paint_icon(
        ui.painter(),
        egui::Rect::from_center_size(
            rect.left_center() + egui::vec2(15.0, 0.0),
            egui::vec2(14.0, 14.0),
        ),
        design::Icon::Folder,
        color,
    );
    ui.painter().galley(
        egui::pos2(rect.left() + 27.0, rect.center().y - galley.size().y / 2.0),
        galley,
        color,
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[cfg(test)]
mod queue_tests {
    use super::*;

    #[test]
    fn background_window_discards_queued_paste() {
        use eframe::App as _;

        let root = std::env::temp_dir().join(format!("mapai-paste-test-{}", std::process::id()));
        let ctx = egui::Context::default();
        let mut app = MapAi::new(&ctx, egui::ColorImage::filled([1, 1], Color32::WHITE), root);
        let mut input = egui::RawInput {
            focused: false,
            events: vec![
                egui::Event::Paste(String::new()),
                egui::Event::WindowFocused(false),
            ],
            ..Default::default()
        };

        app.raw_input_hook(&ctx, &mut input);

        assert_eq!(input.events, [egui::Event::WindowFocused(false)]);
        assert!(app.image_pending.is_none());
    }

    #[test]
    fn dragging_sidebar_works_in_both_directions_and_reserves_chat_space() {
        use egui::{Event, Id, Modifiers, PointerButton, Pos2, RawInput, Rect};
        let root = std::env::temp_dir().join(format!("mapai-sidebar-test-{}", std::process::id()));
        let ctx = egui::Context::default();
        let mut app = MapAi::new(&ctx, egui::ColorImage::filled([1, 1], Color32::WHITE), root.clone());
        let handle_id = Id::new("history").with("__resize");
        let mut frame = |width: f32, events| {
            let output = ctx.run(RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(width, 720.0))),
                events,
                ..RawInput::default()
            }, |ctx| {
                egui::CentralPanel::default().frame(Frame::new()).show(ctx, |ui| {
                    let text_stroke = ui.visuals().widgets.hovered.fg_stroke;
                    app.sidebar(ui);
                    assert_eq!(ui.visuals().widgets.hovered.fg_stroke, text_stroke);
                });
            });
            let center = ctx.read_response(handle_id).unwrap().rect.center();
            let accent = splitter_stroke(design::colors(&ctx), true);
            let highlighted = output.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::LineSegment { points, stroke }
                    if (points[0].x - center.x).abs() < 2.0
                    && (points[1].y - points[0].y).abs() > 600.0
                    && *stroke == accent)
            });
            (center, highlighted)
        };
        let button = |pos, pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE
        };
        let (start, idle_highlight) = frame(1200.0, vec![]);
        assert!(!idle_highlight);
        frame(1200.0, vec![Event::PointerMoved(start)]);
        assert!(frame(1200.0, vec![]).1);
        frame(1200.0, vec![Event::PointerMoved(start), button(start, true)]);
        let right = Pos2::new(600.0, start.y);
        frame(1200.0, vec![Event::PointerMoved(right)]);
        frame(1200.0, vec![]);
        let (wide, drag_highlight) = frame(1200.0, vec![]);
        assert!(drag_highlight);
        assert!((wide.x - 600.0).abs() <= 2.0, "{wide:?}");
        let left = Pos2::new(145.0, start.y);
        frame(1200.0, vec![Event::PointerMoved(left)]);
        frame(1200.0, vec![]);
        let (narrow, _) = frame(1200.0, vec![]);
        assert!((narrow.x - 190.0).abs() <= 2.0, "{narrow:?}");
        frame(1200.0, vec![Event::PointerMoved(right)]);
        frame(1200.0, vec![button(right, false)]);
        frame(760.0, vec![]);
        let (compact, _) = frame(760.0, vec![]);
        assert!(compact.x <= 224.0, "{compact:?}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn split_chat_expands_past_reading_width_and_keeps_both_panes_usable() {
        let available_after_padding = |total, requested| total - diff_width(total, requested) - 48.0;
        for total in [536.0, 856.0, 1696.0] {
            let narrow = available_after_padding(total, total);
            let middle = available_after_padding(total, total / 2.0);
            let wide = available_after_padding(total, 0.0);
            assert!(narrow > 0.0 && narrow <= middle && middle <= wide);
            assert_eq!(conversation_width(narrow, true), narrow);
            assert_eq!(conversation_width(wide, true), wide);
        }
        let wide = available_after_padding(1696.0, 0.0);
        assert!(conversation_width(wide, true) > design::READING_WIDTH);
        assert_eq!(conversation_width(wide, false), design::READING_WIDTH);
    }

    #[test]
    fn dragging_the_splitter_resizes_the_composer_and_closing_recenters_it() {
        use egui::{Event, Id, Modifiers, PointerButton, Pos2, RawInput, Rect};
        let root = std::env::temp_dir().join(format!("mapai-splitter-test-{}", std::process::id()));
        let ctx = egui::Context::default();
        let mut app = MapAi::new(&ctx, egui::ColorImage::filled([1, 1], Color32::WHITE), root.clone());
        let id = app.state.active.unwrap();
        let chat = app.state.chats.iter_mut().find(|chat| chat.id == id).unwrap();
        chat.turns.push(serde_json::from_value(serde_json::json!({
            "prompt": "Chat mẫu", "answer": "Nội dung để kiểm tra cách xuống dòng. ".repeat(35),
            "tools": [], "status": null
        })).unwrap());
        app.catalogs.insert((chat.provider, chat.profile.clone()), CatalogState::Failed("fixture".into()));
        app.selected_diff = Some(DiffSelection {
            chat: id, turn: 0, file: PathBuf::from("README.md"), current: None,
            current_path: None, loading: None, preview: None, message: None,
        });
        let frame = |app: &mut MapAi, events| {
            let _ = ctx.run(RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1700.0, 760.0))),
                ..RawInput::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.chat(ui, ctx));
            });
            ctx.read_response(Id::new(("composer", id))).unwrap().rect
        };
        frame(&mut app, vec![]);
        let initial = frame(&mut app, vec![]);
        let handle = ctx.read_response(Id::new("diff-splitter")).unwrap().rect.center();
        let click = |pos, pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE
        };
        frame(&mut app, vec![Event::PointerMoved(handle), click(handle, true)]);
        let left = handle - egui::vec2(280.0, 0.0);
        frame(&mut app, vec![Event::PointerMoved(left)]);
        frame(&mut app, vec![]);
        let narrow = frame(&mut app, vec![]);
        let right = handle + egui::vec2(300.0, 0.0);
        frame(&mut app, vec![Event::PointerMoved(right)]);
        frame(&mut app, vec![click(right, false)]);
        let wide = frame(&mut app, vec![]);
        assert!(narrow.width() < initial.width() - 200.0, "{narrow:?} vs {initial:?}");
        assert!(wide.width() > initial.width() + 200.0, "{wide:?} vs {initial:?}");
        app.selected_diff = None;
        frame(&mut app, vec![]);
        let centered = frame(&mut app, vec![]);
        assert!(centered.width() <= design::READING_WIDTH);
        assert!(centered.left() > initial.left() + 200.0);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn removing_the_project_folder_detaches_it_or_moves_to_a_clean_chat() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        let root = std::env::temp_dir().join(format!(
            "mapai-folder-{}-{}",
            std::process::id(),
            stamp.as_nanos()
        ));
        let ctx = egui::Context::default();
        let mut app = MapAi::new(
            &ctx,
            egui::ColorImage::filled([1, 1], Color32::WHITE),
            root.clone(),
        );
        let id = app.state.active.unwrap();
        let folder = root.join("project");
        app.state.chats.iter_mut().find(|c| c.id == id).unwrap().directory = Some(folder.clone());
        app.clear_folder(id, &ctx);
        let chat = app.state.chats.iter().find(|c| c.id == id).unwrap();
        assert_eq!(chat.directory, None);
        assert_eq!(app.state.active, Some(id));

        let chat = app.state.chats.iter_mut().find(|c| c.id == id).unwrap();
        chat.directory = Some(folder.clone());
        chat.turns.push(Turn {
            prompt: "Hi".into(),
            provider: Some(Provider::Codex),
            images: vec![],
            attachments: vec![],
            answer: "Hello".into(),
            tools: vec![],
            changes: vec![],
            status: None,
        });
        app.clear_folder(id, &ctx);
        let old = app.state.chats.iter().find(|c| c.id == id).unwrap();
        assert_eq!(old.directory.as_deref(), Some(folder.as_path()));
        let active = app.state.active.unwrap();
        assert_ne!(active, id);
        let fresh = app.state.chats.iter().find(|c| c.id == active).unwrap();
        assert_eq!(fresh.directory, None);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn sent_messages_align_text_left_inside_right_aligned_bubbles() {
        for (width, prompt) in [
            (800.0, "Chào bạn"),
            (300.0, "Dòng đầu tiên có nhiều chữ để tự xuống dòng trong khung.\nDòng tiếp theo."),
        ] {
            let ctx = egui::Context::default();
            design::configure(&ctx);
            let turn = Turn {
                prompt: prompt.into(),
                provider: Some(Provider::Codex),
                images: vec![],
                attachments: vec![],
                answer: String::new(),
                tools: vec![],
                changes: vec![],
                status: None,
            };
            let mut right_edge = 0.0;
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 240.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        right_edge = ui.max_rect().right();
                        turn_view(ui, Provider::Codex, &turn, false, None);
                    });
                },
            );
            let bubble = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Rect(rect) if rect.fill == design::LIGHT.bubble => Some(rect.rect),
                    _ => None,
                })
                .expect("sent message bubble");
            let text = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == prompt => Some(text),
                    _ => None,
                })
                .expect("sent message text");
            assert!((bubble.right() - right_edge).abs() < 1.0);
            assert!(bubble.width() < width * 0.96);
            if prompt.contains('\n') {
                assert!(text.galley.rows.len() > 2);
            }
            for row in &text.galley.rows {
                assert!((text.pos.x + row.pos.x - bubble.left() - 16.0).abs() < 1.0);
            }
        }
    }

    #[test]
    fn chat_copies_only_selected_text() {
        let ctx = egui::Context::default();
        design::configure(&ctx);
        let turn = Turn {
            prompt: "This is the prompt.".into(),
            provider: Some(Provider::Codex),
            images: vec![],
            attachments: vec![],
            answer: "This is the answer. [Reference](https://example.org/) and more.".into(),
            tools: vec![],
            changes: vec![],
            status: None,
        };
        let frame = |events| {
            ctx.run(egui::RawInput { events, ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    turn_view(ui, Provider::Codex, &turn, false, None);
                });
            })
        };
        for (contents, start, end, expected) in [
            ("This is the answer. Reference and more.", 12, 18, "answer"),
            ("This is the prompt.", 12, 18, "prompt"),
        ] {
            let initial = frame(vec![]);
            let text = initial.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == contents => Some(text),
                _ => None,
            }).expect("message text");
            let position = |index| {
                text.pos + text.galley.pos_from_cursor(egui::text::CCursor::new(index)).center().to_vec2()
            };
            let button = |pos, pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            let from = position(start);
            let to = position(end);
            frame(vec![egui::Event::PointerMoved(from)]);
            frame(vec![button(from, true)]);
            frame(vec![egui::Event::PointerMoved(to)]);
            frame(vec![button(to, false)]);
            let commands = frame(vec![egui::Event::Copy]).platform_output.commands;
            assert!(commands.iter().any(
                |command| matches!(command, egui::OutputCommand::CopyText(text) if text == expected)
            ), "expected {expected:?}, got {commands:?}");
        }
    }

    #[test]
    fn sent_images_are_drawn_above_the_message_bubble() {
        let root = std::env::temp_dir().join(format!("mapai-sent-images-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let images: Vec<_> = (0..15).map(|index| {
            let path = root.join(format!("{index}.jpg"));
            image::RgbImage::from_pixel(4, 3, image::Rgb([40, 80, 100])).save(&path).unwrap();
            path
        }).collect();
        let ctx = egui::Context::default();
        design::configure(&ctx);
        let turn = Turn {
            prompt: "Mười lăm ảnh".into(), provider: Some(Provider::Codex), images,
            attachments: vec![], answer: String::new(), tools: vec![], changes: vec![], status: None,
        };
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 400.0),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    turn_view(ui, Provider::Codex, &turn, false, None);
                });
            },
        );
        let bubble = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect) if rect.fill == design::LIGHT.bubble => Some(rect.rect),
                _ => None,
            })
            .expect("sent bubble");
        let render = ctx.tessellate(output.shapes, output.pixels_per_point);
        let texture_ids: Vec<_> = turn.images.iter().map(|path| sent_image_preview(&ctx, path).unwrap().id()).collect();
        let mut row_positions = Vec::new();
        for id in texture_ids {
            let mesh = render.iter().find_map(|entry| match &entry.primitive {
                egui::epaint::Primitive::Mesh(mesh) if mesh.texture_id == id => Some(mesh),
                _ => None,
            }).expect("drawn attachment");
            assert!(mesh.vertices.iter().all(|vertex| vertex.pos.y < bubble.top()));
            row_positions.push(mesh.vertices[0].pos.y);
        }
        assert!(row_positions.windows(2).any(|rows| rows[0] < rows[1]));
        for path in turn.images { std::fs::remove_file(path).unwrap(); }
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn enter_queues_followups_and_send_now_prioritizes_the_selected_message() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        let root = std::env::temp_dir().join(format!(
            "mapai-queue-{}-{}",
            std::process::id(),
            stamp.as_nanos()
        ));
        let ctx = egui::Context::default();
        let mut app = MapAi::new(
            &ctx,
            egui::ColorImage::filled([1, 1], Color32::WHITE),
            root.clone(),
        );
        let id = app.state.active.unwrap();
        let (run, events) = Run::simulated();
        app.runners.insert(id, run);
        app.state.chats[0].turns.push(Turn {
            prompt: "First".into(),
            provider: Some(Provider::Codex),
            images: vec![],
            attachments: vec![],
            answer: String::new(),
            tools: vec![],
            changes: vec![],
            status: Some(run::RUNNING.into()),
        });
        let field = egui::Id::new(("composer", id));
        let images: Vec<_> = (0..7)
            .map(|index| root.join(format!("{index}.jpg")))
            .collect();
        for path in &images {
            let (sender, receiver) = mpsc::channel();
            sender
                .send(Ok(pasted_image::Captured {
                    path: path.clone(),
                    preview: egui::ColorImage::filled([1, 1], Color32::WHITE),
                }))
                .unwrap();
            app.image_pending = Some((id, receiver));
            app.poll(&ctx);
        }
        for text in ["Second", "Third"] {
            app.drafts.insert(id, text.into());
            let _ = ctx.run(
                egui::RawInput {
                    events: [true, false]
                        .into_iter()
                        .map(|pressed| egui::Event::Key {
                            key: egui::Key::Enter,
                            physical_key: None,
                            pressed,
                            repeat: false,
                            modifiers: egui::Modifiers::NONE,
                        })
                        .collect(),
                    ..Default::default()
                },
                |ctx| {
                    ctx.memory_mut(|memory| memory.request_focus(field));
                    egui::CentralPanel::default()
                        .show(ctx, |ui| app.composer(ui, ctx, id, Provider::Codex, true));
                },
            );
        }
        assert_eq!(app.state.chats[0].turns.len(), 1);
        assert!(app.runners.contains_key(&id));
        let saved = store::initialize(&root).unwrap();
        assert_eq!(saved.pending[&id][0].images, images);
        assert_eq!(
            saved.pending[&id]
                .iter()
                .map(|message| message.prompt.as_str())
                .collect::<Vec<_>>(),
            ["Second", "Third"]
        );
        assert!(!app.runners[&id].is_cancelling());
        app.send_queued_now(id, 1);
        assert!(app.runners[&id].is_cancelling());
        assert_eq!(app.state.chats[0].turns.len(), 1);
        assert_eq!(app.state.pending[&id][0].prompt, "Third");
        assert_eq!(app.state.pending[&id][1].prompt, "Second");
        app.send_queued_now(id, 1);
        let saved = store::initialize(&root).unwrap();
        assert_eq!(saved.pending[&id][0].prompt, "Third");

        events
            .send(Event::Update(Update::Delta("Partial reply".into())))
            .unwrap();
        events.send(Event::Done(Err("Đã dừng lượt chạy.".into()))).unwrap();
        app.poll(&ctx);
        assert!(!app.runners.contains_key(&id));
        assert_eq!(app.state.chats[0].turns[0].answer, "Partial reply");
        assert!(app.state.chats[0].turns[0].status.is_some());
        assert_eq!(app.state.pending[&id].len(), 2);
        std::fs::remove_file(root.join("sessions.json")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

fn sent_image_preview(ctx: &egui::Context, path: &std::path::Path) -> Option<egui::TextureHandle> {
    type Previews = std::sync::Arc<std::sync::Mutex<HashMap<PathBuf, Option<egui::TextureHandle>>>>;
    let cache = ctx.data_mut(|data| {
        data.get_temp_mut_or_default::<Previews>(egui::Id::new("sent-image-previews")).clone()
    });
    let mut cache = cache.lock().ok()?;
    if let Some(preview) = cache.get(path) {
        return preview.clone();
    }
    let preview = image::open(path).ok().map(|image| {
        let thumbnail = image.thumbnail(160, 100).into_rgba8();
        let color = egui::ColorImage::from_rgba_unmultiplied(
            [thumbnail.width() as usize, thumbnail.height() as usize], thumbnail.as_raw(),
        );
        ctx.load_texture("sent-image", color, egui::TextureOptions::LINEAR)
    });
    if cache.len() >= 128 {
        cache.clear();
    }
    cache.insert(path.to_path_buf(), preview.clone());
    preview
}

fn turn_view(
    ui: &mut egui::Ui,
    provider: Provider,
    turn: &Turn,
    running: bool,
    project: Option<&std::path::Path>,
) -> (Option<(String, bool)>, Option<PathBuf>) {
    let palette = design::colors(ui.ctx());
    let mut open_diff = None;
    let mut open_image = None;
    let width = ui.available_width();
    if !turn.images.is_empty() {
        let spacing = ui.spacing().item_spacing.x;
        let columns = (((width + spacing) / (96.0 + spacing)) as usize).clamp(1, turn.images.len());
        let max_width = ((width + spacing) / columns as f32 - spacing).clamp(1.0, 132.0);
        for row in turn.images.chunks(columns) {
            let row_size = egui::vec2(width, 82.0);
            if !ui.is_rect_visible(egui::Rect::from_min_size(ui.cursor().min, row_size)) {
                ui.allocate_space(row_size);
                continue;
            }
            ui.allocate_ui_with_layout(row_size, Layout::right_to_left(Align::Center), |ui| {
                for path in row.iter().rev() {
                    if let Some(preview) = sent_image_preview(ui.ctx(), path) {
                        let size = preview.size_vec2();
                        let scale = (max_width / size.x).min(82.0 / size.y);
                        let response = ui
                            .add(
                                egui::Image::new((preview.id(), size * scale))
                                    .corner_radius(8)
                                    .sense(egui::Sense::click()),
                            )
                            .on_hover_text("Xem ảnh đã gửi")
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Xem ảnh đã gửi"));
                        if response.clicked() {
                            open_image = Some(path.clone());
                        }
                    } else {
                        ui.label(design::note("Ảnh không còn"));
                    }
                }
            });
        }
        ui.add_space(6.0);
    }
    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
        Frame::new()
            .fill(palette.bubble)
            .corner_radius(egui::CornerRadius {
                nw: 16,
                ne: 16,
                sw: 16,
                se: 6,
            })
            .inner_margin(Margin::symmetric(16, 12))
            .show(ui, |ui| {
                ui.set_max_width(width * 0.80);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    ui.add(
                        egui::Label::new(RichText::new(&turn.prompt).size(15.0).color(palette.ink))
                            .wrap()
                            .halign(Align::Min)
                            .selectable(true),
                    );
                    if !turn.attachments.is_empty() {
                        ui.horizontal_wrapped(|ui| {
                            for path in &turn.attachments {
                                let name = path
                                    .file_name()
                                    .unwrap_or(path.as_os_str())
                                    .to_string_lossy();
                                ui.label(design::note(format!("· {name}")))
                                    .on_hover_text(path.display().to_string());
                            }
                        });
                    }
                });
            });
    });
    ui.add_space(20.0);
    design::agent_label(ui, provider);
    ui.add_space(9.0);
    if !turn.answer.is_empty() {
        open_diff = markdown::show(ui, &turn.answer, |target| {
            file_diff::matching_file(&turn.changes, project, target).is_some()
                || file_diff::is_local_reference(target)
        }).map(|target| (target, true));
    } else if running {
        design::typing(ui);
    }
    if !turn.changes.is_empty() {
        ui.horizontal_wrapped(|ui| {
            for file in &turn.changes {
                let path = file.path.to_string_lossy();
                if ui
                    .add(design::chip(egui::RichText::new(path.as_ref()).size(13.0).color(palette.accent)))
                    .on_hover_text(path.as_ref())
                    .clicked()
                {
                    let media = file_preview::is_media(&file.path);
                    open_diff = Some((path.into_owned(), media));
                }
            }
        });
    }
    if !turn.tools.is_empty() {
        ui.add_space(6.0);
        egui::CollapsingHeader::new(
            RichText::new(format!("Hoạt động · {}", turn.tools.len()))
                .size(12.5)
                .color(palette.muted),
        )
        .id_salt("tools")
        .icon(design::paint_disclosure)
        .show(ui, |ui| {
            Frame::new()
                .fill(palette.code_bg)
                .corner_radius(8)
                .inner_margin(Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 3.0;
                    for detail in &turn.tools {
                        if file_diff::matching_file(&turn.changes, project, detail).is_some() {
                            if ui
                                .add(
                                    egui::Label::new(RichText::new(detail).color(palette.accent))
                                        .sense(egui::Sense::click()),
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text(detail)
                                .clicked()
                            {
                                open_diff = Some((detail.clone(), false));
                            }
                            continue;
                        }
                        ui.add(
                            egui::Label::new(
                                RichText::new(detail)
                                    .monospace()
                                    .size(12.0)
                                    .color(palette.muted),
                            )
                            .truncate(),
                        )
                        .on_hover_text(detail);
                    }
                });
        });
    }
    match turn.status.as_deref() {
        Some("Đang chạy") | None => {}
        Some(status) => {
            ui.add_space(6.0);
            design::feedback(ui, design::Feedback::Error, status, false);
        }
    }
    ui.add_space(34.0);
    (open_diff, open_image)
}

/// `MAPAI_SCREENSHOT=/path.png` saves one frame and quits (visual checks only).
fn debug_screenshot(ctx: &egui::Context) {
    let Some(path) = std::env::var_os("MAPAI_SCREENSHOT") else {
        return;
    };
    for event in ctx.input(|input| input.raw.events.clone()) {
        if let egui::Event::Screenshot { image, .. } = event {
            let _ = image::RgbaImage::from_raw(
                image.size[0] as u32,
                image.size[1] as u32,
                image.as_raw().to_vec(),
            )
            .map(|frame| frame.save(&path));
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
    }
    let frame = std::env::var("MAPAI_SCREENSHOT_FRAME")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(20);
    if ctx.cumulative_frame_nr() == frame {
        ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
    }
    ctx.request_repaint_after(Duration::from_millis(50));
}

fn open_antigravity_app() -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        Command::new("/usr/bin/open")
            .args(["-a", "Antigravity"])
            .spawn()
            .map(drop)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let app = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_default()
            .join("Programs")
            .join("Antigravity")
            .join("Antigravity.exe");
        if app.is_file() {
            Command::new(app).spawn().map(drop)
        } else {
            platform::open("https://antigravity.google/download")
        }
    }
}

#[cfg(test)]
mod multi_window_tests {
    use super::*;

    fn test_app(name: &str) -> (egui::Context, MapAi, PathBuf) {
        let root = std::env::temp_dir().join(format!("mapai-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ctx = egui::Context::default();
        let app = MapAi::new(&ctx, egui::ColorImage::filled([1, 1], Color32::WHITE), root.clone());
        (ctx, app, root)
    }

    #[test]
    fn smart_new_window_opens_db_ssh_api_then_chat_and_shares_state() {
        let (ctx, mut app, root) = test_app("mw-smart");
        assert_eq!(app.mode, Mode::Chat);
        assert_eq!(app.next_new_window_mode(), Mode::Db);

        let db_vp = app.open_window(app.next_new_window_mode(), None, &ctx);
        assert_eq!(app.windows.len(), 1);
        assert_eq!(app.windows[0].mode, Mode::Db);
        assert!(app.db.is_some());
        assert!(app.ssh.is_some());

        // Opening DB again focuses the existing DB window instead of duplicating it.
        assert_eq!(app.open_window(Mode::Db, None, &ctx), db_vp);
        assert_eq!(app.windows.len(), 1);

        // Next smart window picks SSH, API, then Chat (multiple chat windows allowed).
        assert_eq!(app.next_new_window_mode(), Mode::Ssh);
        let ssh_vp = app.open_window(app.next_new_window_mode(), None, &ctx);
        assert_eq!(app.windows.len(), 2);
        assert_eq!(app.open_window(Mode::Ssh, None, &ctx), ssh_vp);

        assert_eq!(app.next_new_window_mode(), Mode::Api);
        let api_vp = app.open_window(app.next_new_window_mode(), None, &ctx);
        assert_eq!(app.open_window(Mode::Api, None, &ctx), api_vp);
        assert!(app.api.is_some());

        assert_eq!(app.next_new_window_mode(), Mode::Chat);
        app.new_chat(Provider::Codex, String::new(), None);
        let second_chat = app.state.active.unwrap();
        let chat_vp = app.open_window(Mode::Chat, Some(second_chat), &ctx);
        assert_ne!(chat_vp, egui::ViewportId::ROOT);
        assert_eq!(app.windows.len(), 4);
        assert_eq!(app.windows[3].active_chat, Some(second_chat));

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn swapping_mode_and_promoting_secondary_on_root_close_preserve_workspaces() {
        let (ctx, mut app, root) = test_app("mw-swap-promote");
        let db_vp = app.open_window(Mode::Db, None, &ctx);
        assert_eq!(app.mode, Mode::Chat);
        assert_eq!(app.windows[0].mode, Mode::Db);

        // Swapping DB into root moves Chat into the secondary window.
        app.swap_window_mode(egui::ViewportId::ROOT, Mode::Db, &ctx);
        assert_eq!(app.mode, Mode::Db);
        assert_eq!(app.windows[0].mode, Mode::Chat);
        assert_eq!(app.windows[0].viewport_id(), db_vp);

        // Closing root promotes the secondary window into root instead of quitting.
        assert!(app.promote_first_secondary(&ctx));
        assert_eq!(app.mode, Mode::Chat);
        assert!(app.windows.is_empty());
        // With no secondary windows left, closing root allows exit.
        assert!(!app.promote_first_secondary(&ctx));

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    #[ignore = "runs against the authenticated Claude and Codex CLIs and uses their quota"]
    fn live_chat_continues_its_session_and_switches_agent_with_history() {
        let (ctx, mut app, root) = test_app("live-continue");
        let id = app.state.active.unwrap();
        app.set_chat_account(&ctx, id, Provider::Claude, String::new());
        let model = ModelChoice { model: "haiku".into(), effort: String::new() };
        app.state.set_model(Provider::Claude, String::new(), model.clone());
        let mut say = |app: &mut MapAi, prompt: &str| {
            app.catalogs.insert((Provider::Claude, String::new()), CatalogState::Ready(Catalog {
                models: vec![provider::Model { id: "haiku".into(), label: "haiku".into(), efforts: Vec::new(), default_effort: String::new() }],
                ..Catalog::default()
            }));
            app.state.set_model(Provider::Claude, String::new(), model.clone());
            let message = store::PendingMessage { prompt: prompt.into(), attachments: Vec::new(), images: Vec::new(), from_phone: false };
            app.enqueue(&ctx, id, message);
            assert!(app.runners.contains_key(&id), "{:?}", app.notice);
            while app.runners.contains_key(&id) {
                app.poll(&ctx);
                std::thread::sleep(std::time::Duration::from_millis(40));
            }
            let chat = app.state.chats.iter().find(|chat| chat.id == id).unwrap();
            let turn = chat.turns.last().unwrap();
            eprintln!("{:?} {:?} {:?} {:?} {}", chat.provider, chat.remote, turn.status, turn.answer, chat.context_tokens);
            assert!(turn.status.is_none() && chat.context_tokens > 0 && chat.last_used > 0);
            (chat.remote.clone().unwrap(), turn.answer.clone())
        };
        let ask = "Which word did I ask you to remember? Reply with it only. No tools.";
        let (first, _) = say(&mut app, "Remember the word MANGO-77. No tools, no saved memories. Reply OK.");
        let (again, answer) = say(&mut app, ask);
        assert_eq!(first, again);
        assert!(answer.contains("MANGO-77"));
        app.set_chat_account(&ctx, id, Provider::Codex, String::new());
        let (_, answer) = say(&mut app, ask);
        assert!(answer.contains("MANGO-77"));
        app.set_chat_account(&ctx, id, Provider::Claude, String::new());
        let (back, _) = say(&mut app, ask);
        assert_ne!(back, first);
        std::thread::sleep(std::time::Duration::from_secs(2));
        let sessions: Vec<_> = app.state.chats.iter().find(|chat| chat.id == id).unwrap().sessions().collect();
        assert_eq!(sessions.len(), 3);
        for session in sessions {
            match session.provider {
                Provider::Claude => run::delete_claude_session(&root, "", &session.id).unwrap(),
                _ => run::delete_codex_thread(&root, "", &session.id).unwrap(),
            }
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn deleting_chat_updates_secondary_chat_windows() {
        let (ctx, mut app, root) = test_app("mw-delete-chat");
        let first = app.state.active.unwrap();
        // Give the first chat a turn so new_chat keeps it instead of replacing an empty chat.
        app.state.chats[0].turns.push(Turn {
            prompt: "hello".into(),
            attachments: Vec::new(),
            images: Vec::new(),
            answer: "world".into(),
            tools: Vec::new(),
            changes: Vec::new(),
            provider: Some(Provider::Codex),
            status: None,
        });
        app.new_chat(Provider::Codex, String::new(), None);
        let second = app.state.active.unwrap();
        assert_ne!(first, second);
        app.open_window(Mode::Chat, Some(second), &ctx);
        app.state.active = Some(first);

        app.remove_chat(second, false);
        assert_eq!(app.windows[0].active_chat, Some(first));

        let _ = std::fs::remove_dir_all(root);
    }
}
