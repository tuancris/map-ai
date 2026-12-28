//! API workspace: a small, fast client for trying HTTP APIs. Paste a cURL
//! command, press send, read the response, copy the cURL back out.
//! Everything saves itself to `api.json` in the app data folder.

mod code;
mod curl;
mod http;
mod json;
mod model;
mod view;

use crate::design::{self, Feedback, Icon};
use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, Frame, Layout, Margin, Rect, Sense, Stroke};
use model::{Library, Pair, Request};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};

const SAVE_DELAY: Duration = Duration::from_millis(700);

struct Pending {
    started: Instant,
    result: mpsc::Receiver<Result<http::Reply, http::Failure>>,
    request: Request,
}

/// What happened when a request was last sent, and how its response is shown.
#[derive(Default)]
struct Exchange {
    pending: Option<Pending>,
    result: Option<Result<http::Reply, http::Failure>>,
    raw: bool,
    headers: bool,
    find: Option<Find>,
    cache: code::Cache,
    /// Line starts of the shown text; the flag is `raw`.
    lines: Option<(bool, Vec<usize>)>,
}

#[derive(Default)]
struct Find {
    query: String,
    /// What `matches` was computed for.
    done: Option<(String, bool)>,
    matches: Vec<(usize, usize)>,
    at: usize,
    jump: bool,
    focus: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Section {
    #[default]
    Params,
    Auth,
    Headers,
    Body,
    Options,
}

enum Target {
    /// Row of the multipart table of a request.
    Field(u64, usize),
    Body(u64),
    /// Save the response of a request.
    Save(u64),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Item {
    Request(u64),
    Folder(u64),
}

enum Dialog {
    Import { text: String, error: Option<String>, opened: bool },
    Variables,
    Rename { item: Item, name: String, opened: bool },
    Delete(Item),
}

enum Act {
    New(Option<u64>),
    Open(u64),
    Close(u64),
    Duplicate(u64),
    CopyCurl(u64),
    Move(u64, Option<u64>),
    Rename(Item),
    Delete(Item),
    NewFolder,
    Toggle(u64),
    ToggleHistory,
    Past(usize),
    ClearHistory,
    Import,
    Variables,
}

enum Row {
    Folder(usize),
    Request(usize, bool),
    Empty,
    Gap,
    History,
    Past(usize),
}

pub struct Workspace {
    path: PathBuf,
    library: Library,
    /// False when the saved file could not be read; it is then left untouched.
    writable: bool,
    unsaved: Option<Instant>,
    /// Bumped on every edit, so the cURL panel knows when to regenerate.
    revision: u64,
    exchanges: HashMap<u64, Exchange>,
    section: Section,
    filter: String,
    dialog: Option<Dialog>,
    notice: Option<(Feedback, String, Instant)>,
    shell: curl::Shell,
    curl: Option<(u64, u64, curl::Shell, Result<String, String>)>,
    curl_cache: code::Cache,
    body_cache: code::Cache,
    picks: (mpsc::Sender<(Target, PathBuf)>, mpsc::Receiver<(Target, PathBuf)>),
    focus_url: bool,
    /// Share of the height given to the request editor.
    split: f32,
}

pub fn method_color(ctx: &egui::Context, method: &str) -> Color32 {
    let dark = ctx.theme() == egui::Theme::Dark;
    let pick = |light: (u8, u8, u8), night: (u8, u8, u8)| {
        let (r, g, b) = if dark { night } else { light };
        Color32::from_rgb(r, g, b)
    };
    match method {
        "GET" => pick((28, 122, 74), (120, 211, 160)),
        "POST" => pick((160, 92, 8), (240, 190, 105)),
        "PUT" => pick((30, 95, 190), (125, 175, 255)),
        "PATCH" => pick((125, 60, 170), (205, 160, 245)),
        "DELETE" => pick((190, 45, 40), (255, 135, 125)),
        _ => design::colors(ctx).muted,
    }
}

/// Green 2xx, blue 3xx, amber 4xx, red 5xx.
fn status_color(ctx: &egui::Context, status: u16) -> Color32 {
    method_color(ctx, match status {
        200..=299 => "GET",
        300..=399 => "PUT",
        400..=499 => "POST",
        100..=199 => "",
        _ => "DELETE",
    })
}

fn short_method(method: &str) -> &str {
    match method {
        "DELETE" => "DEL",
        "OPTIONS" => "OPT",
        other => other.get(..5).unwrap_or(other),
    }
}

fn keys(text: &str) -> String {
    if cfg!(target_os = "macos") {
        text.replace("Ctrl+", "⌘")
    } else {
        text.to_owned()
    }
}

/// Current clipboard text, when it is a cURL command.
fn clipboard_curl() -> Option<String> {
    #[cfg(all(windows, not(test)))]
    {
        let text = arboard::Clipboard::new().and_then(|mut c| c.get_text()).ok()?;
        curl::is_curl(&text).then_some(text)
    }
    #[cfg(not(all(windows, not(test))))]
    None
}

fn paint_text(ui: &egui::Ui, at: egui::Pos2, text: &str, font: egui::FontId, color: Color32, width: f32) -> f32 {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(10.0));
    let galley = ui.fonts(|f| f.layout_job(job));
    let used = galley.size().x;
    ui.painter().galley(pos2(at.x, at.y - galley.size().y / 2.0), galley, color);
    used
}

fn menu(ui: &mut egui::Ui, label: &str) -> bool {
    let clicked = ui.add(design::quiet(label)).clicked();
    if clicked {
        ui.close();
    }
    clicked
}

impl Workspace {
    pub fn new(root: &std::path::Path) -> Self {
        let path = root.join("api.json");
        let (library, error) = match Library::load(&path) {
            Ok(library) => (library, None),
            Err(e) => (Library::default(), Some(e)),
        };
        Self {
            path,
            library,
            writable: error.is_none(),
            unsaved: None,
            revision: 0,
            exchanges: HashMap::new(),
            section: Section::default(),
            filter: String::new(),
            dialog: None,
            notice: error.map(|e| {
                let text = format!("Không đọc được api.json nên thay đổi trong phiên này sẽ không được lưu. {e}");
                (Feedback::Error, text, Instant::now())
            }),
            shell: curl::Shell::Bash,
            curl: None,
            curl_cache: code::Cache::default(),
            body_cache: code::Cache::default(),
            picks: mpsc::channel(),
            focus_url: false,
            split: 0.42,
        }
    }

    pub fn running(&self) -> bool {
        self.exchanges.values().any(|e| e.pending.is_some())
    }

    fn touch(&mut self) {
        self.revision += 1;
        self.unsaved.get_or_insert_with(Instant::now);
    }

    pub fn save(&mut self) {
        if self.unsaved.take().is_none() || !self.writable {
            return;
        }
        let result = serde_json::to_vec(&self.library)
            .map_err(std::io::Error::other)
            .and_then(|data| crate::ssh::vault::write_private(&self.path, &data));
        if let Err(e) = result {
            self.tell(Feedback::Error, format!("Chưa lưu được request: {e}"));
        }
    }

    fn tell(&mut self, kind: Feedback, text: impl Into<String>) {
        self.notice = Some((kind, text.into(), Instant::now()));
    }

    /// Collects finished requests and saves pending edits. Called every frame.
    pub fn poll(&mut self, ctx: &egui::Context) {
        let mut finished = Vec::new();
        for exchange in self.exchanges.values_mut() {
            let Some(pending) = &exchange.pending else { continue };
            let result = match pending.result.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => continue,
                Err(mpsc::TryRecvError::Disconnected) => Err(http::Failure {
                    text: "Request bị dừng ngoài ý muốn.".into(),
                    certificate: false,
                    elapsed: pending.started.elapsed(),
                }),
            };
            let (status, time) = match &result {
                Ok(reply) => (reply.status, reply.total),
                Err(failure) => (0, failure.elapsed),
            };
            finished.push((pending.request.clone(), status, time.as_millis() as u64));
            exchange.pending = None;
            exchange.lines = None;
            if let Some(find) = &mut exchange.find {
                find.done = None;
            }
            exchange.result = Some(result);
        }
        for (request, status, millis) in finished {
            self.library.remember(&request, status, millis);
            self.unsaved.get_or_insert_with(Instant::now);
        }
        while let Ok((target, path)) = self.picks.1.try_recv() {
            self.picked(target, path);
        }
        if let Some(since) = self.unsaved {
            match SAVE_DELAY.checked_sub(since.elapsed()) {
                Some(left) if !left.is_zero() => ctx.request_repaint_after(left),
                _ => self.save(),
            }
        }
    }

    fn picked(&mut self, target: Target, path: PathBuf) {
        let text = path.display().to_string();
        match target {
            Target::Save(id) => {
                let Some(Ok(reply)) = self.exchanges.get(&id).and_then(|e| e.result.as_ref()) else { return };
                match std::fs::write(&path, &reply.body) {
                    Ok(()) => self.tell(Feedback::Success, format!("Đã lưu {text}")),
                    Err(e) => self.tell(Feedback::Error, format!("Không lưu được tệp: {e}")),
                }
                return;
            }
            Target::Body(id) => {
                if let Some(r) = self.library.requests.iter_mut().find(|r| r.id == id) {
                    r.body.file = text;
                }
            }
            Target::Field(id, index) => {
                let request = self.library.requests.iter_mut().find(|r| r.id == id);
                if let Some(field) = request.and_then(|r| r.body.fields.get_mut(index)) {
                    field.value = text;
                }
            }
        }
        self.touch();
    }

    fn pick(&self, target: Target, ctx: &egui::Context) {
        let sender = self.picks.0.clone();
        let ctx = ctx.clone();
        let target = std::sync::Mutex::new(Some(target));
        crate::run::choose_path(crate::run::Picker::File, move |path| {
            if let (Ok(Some(path)), Some(target)) = (path, target.lock().ok().and_then(|mut t| t.take())) {
                let _ = sender.send((target, path));
                ctx.request_repaint();
            }
        });
    }

    fn pick_save(&self, id: u64, name: &str, ctx: &egui::Context) {
        let sender = self.picks.0.clone();
        let ctx = ctx.clone();
        crate::run::save_path("Lưu phản hồi", name, move |path| {
            if let Ok(Some(path)) = path {
                let _ = sender.send((Target::Save(id), path));
                ctx.request_repaint();
            }
        });
    }

    fn send(&mut self, id: u64, ctx: &egui::Context) {
        let Some(request) = self.library.request(id).cloned() else { return };
        if self.exchanges.get(&id).is_some_and(|e| e.pending.is_some()) {
            return;
        }
        let prepared = match model::prepare(&request, &self.library.vars) {
            Ok(prepared) => prepared,
            Err(e) => return self.tell(Feedback::Error, e),
        };
        self.notice = None;
        let (sender, result) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = sender.send(http::send(prepared));
            ctx.request_repaint();
        });
        self.exchanges.entry(id).or_default().pending = Some(Pending { started: Instant::now(), result, request });
    }

    /// Creates a request from a cURL command and opens it. A blank open tab is reused.
    fn import(&mut self, text: &str) -> Result<(), String> {
        let imported = curl::parse(text)?;
        let mut request = imported.request;
        let blank = self.library.active.and_then(|id| self.library.request(id)).filter(|r| r.is_blank()).map(|r| (r.id, r.folder));
        if let Some((id, folder)) = blank {
            request.id = id;
            request.folder = folder;
            if let Some(slot) = self.library.requests.iter_mut().find(|r| r.id == id) {
                *slot = request.clone();
            }
        } else {
            self.library.add(request.clone());
        }
        self.section = match () {
            _ if request.body.kind != model::BodyKind::None => Section::Body,
            _ if !request.params.is_empty() => Section::Params,
            _ if !request.headers.is_empty() => Section::Headers,
            _ => Section::Params,
        };
        self.touch();
        if imported.skipped.is_empty() {
            self.tell(Feedback::Success, "Đã tạo request từ cURL.");
        } else {
            self.tell(Feedback::Info, format!("Đã tạo request. Bỏ qua phần chưa hỗ trợ: {}", imported.skipped.join(", ")));
        }
        Ok(())
    }

    fn curl_text(&self, id: u64, shell: curl::Shell) -> Result<String, String> {
        let request = self.library.request(id).ok_or("Request không còn tồn tại.")?;
        Ok(curl::write(&model::prepare(request, &self.library.vars)?, shell))
    }

    fn open_import(&mut self) {
        let text = clipboard_curl().unwrap_or_default();
        self.dialog = Some(Dialog::Import { text, error: None, opened: false });
    }

    fn act(&mut self, act: Act, ctx: &egui::Context) {
        match act {
            Act::New(folder) => {
                if let Some(f) = self.library.folders.iter_mut().find(|f| Some(f.id) == folder) {
                    f.closed = false;
                }
                self.library.add(Request { folder, ..Default::default() });
                self.section = Section::Params;
                self.focus_url = true;
            }
            Act::Open(id) => self.library.show(id),
            Act::Close(id) => {
                self.library.close(id);
                if self.library.request(id).is_none() {
                    self.exchanges.remove(&id);
                }
            }
            Act::Duplicate(id) => {
                if let Some(mut copy) = self.library.request(id).cloned() {
                    copy.name = format!("{} (bản sao)", copy.title());
                    self.library.add(copy);
                }
            }
            Act::CopyCurl(id) => {
                match self.curl_text(id, self.shell) {
                    Ok(text) => {
                        ctx.copy_text(text);
                        self.tell(Feedback::Success, "Đã copy lệnh cURL.");
                    }
                    Err(e) => self.tell(Feedback::Error, e),
                }
                return;
            }
            Act::Move(id, folder) => {
                if let Some(r) = self.library.requests.iter_mut().find(|r| r.id == id) {
                    r.folder = folder;
                }
            }
            Act::Rename(item) => {
                let name = match item {
                    Item::Request(id) => self.library.request(id).map(Request::title),
                    Item::Folder(id) => self.library.folders.iter().find(|f| f.id == id).map(|f| f.name.clone()),
                };
                self.dialog = name.map(|name| Dialog::Rename { item, name, opened: false });
                return;
            }
            Act::Delete(item) => {
                self.dialog = Some(Dialog::Delete(item));
                return;
            }
            Act::NewFolder => {
                let id = self.library.next();
                self.library.folders.push(model::Folder { id, name: "Thư mục mới".into(), closed: false });
                self.dialog = Some(Dialog::Rename { item: Item::Folder(id), name: "Thư mục mới".into(), opened: false });
            }
            Act::Toggle(id) => {
                if let Some(f) = self.library.folders.iter_mut().find(|f| f.id == id) {
                    f.closed = !f.closed;
                }
            }
            Act::ToggleHistory => self.library.history_open = !self.library.history_open,
            Act::Past(index) => {
                let Some(past) = self.library.history.get(index).map(|p| p.request.clone()) else { return };
                // The request is often still in the list; open that one.
                match self.library.requests.iter().find(|r| r.same_call(&past)).map(|r| r.id) {
                    Some(id) => self.library.show(id),
                    None => {
                        self.library.add(past);
                    }
                }
            }
            Act::ClearHistory => self.library.history.clear(),
            Act::Import => return self.open_import(),
            Act::Variables => {
                self.dialog = Some(Dialog::Variables);
                return;
            }
        }
        self.touch();
    }

    fn remove(&mut self, item: Item) {
        match item {
            Item::Request(id) => {
                self.library.remove(id);
                self.exchanges.remove(&id);
            }
            Item::Folder(id) => {
                let inside: Vec<u64> = self.library.requests.iter().filter(|r| r.folder == Some(id)).map(|r| r.id).collect();
                for request in inside {
                    self.library.remove(request);
                    self.exchanges.remove(&request);
                }
                self.library.folders.retain(|f| f.id != id);
            }
        }
        self.touch();
    }

    // ---- sidebar -----------------------------------------------------------

    fn rows(&self) -> Vec<Row> {
        let query = self.filter.trim().to_lowercase();
        let hit = |r: &Request| {
            query.is_empty() || r.title().to_lowercase().contains(&query) || r.url.to_lowercase().contains(&query)
        };
        let requests = &self.library.requests;
        let mut rows = Vec::new();
        for (at, folder) in self.library.folders.iter().enumerate() {
            let named = folder.name.to_lowercase().contains(&query);
            let inside: Vec<usize> = (0..requests.len())
                .filter(|i| requests[*i].folder == Some(folder.id) && (named || hit(&requests[*i])))
                .collect();
            if inside.is_empty() && !named {
                continue;
            }
            rows.push(Row::Folder(at));
            if !folder.closed || !query.is_empty() {
                rows.extend(inside.into_iter().map(|i| Row::Request(i, true)));
            }
        }
        rows.extend((0..requests.len()).filter(|i| requests[*i].folder.is_none() && hit(&requests[*i])).map(|i| Row::Request(i, false)));
        if rows.is_empty() {
            rows.push(Row::Empty);
        }
        if !self.library.history.is_empty() {
            rows.push(Row::Gap);
            rows.push(Row::History);
            if self.library.history_open {
                rows.extend((0..self.library.history.len()).filter(|i| hit(&self.library.history[*i].request)).map(Row::Past));
            }
        }
        rows
    }

    pub fn sidebar(&mut self, ui: &mut egui::Ui) {
        let palette = design::colors(ui.ctx());
        let mut acts = Vec::new();
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            let (icon, _) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::hover());
            ui.painter().rect_filled(icon, 6, palette.accent_soft);
            design::paint_icon(ui.painter(), icon.shrink(2.0), Icon::Api, palette.accent);
            ui.add_space(2.0);
            ui.label(design::headline("API", 17.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if design::icon_button(ui, Icon::FolderPlus, "Thư mục mới", true).clicked() {
                    acts.push(Act::NewFolder);
                }
            });
        });
        ui.add_space(15.0);
        if design::primary_row(ui, Icon::Plus, "Request mới").clicked() {
            acts.push(Act::New(None));
        }
        if design::nav_row(ui, Icon::Terminal, "Dán cURL", false).on_hover_text(keys("Ctrl+O")).clicked() {
            acts.push(Act::Import);
        }
        ui.add_space(8.0);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
        let edit = child.add(
            egui::TextEdit::singleline(&mut self.filter)
                .hint_text("Lọc request…")
                .desired_width(rect.width())
                .margin(Margin { left: 28, right: 8, top: 6, bottom: 6 }),
        );
        design::paint_icon(
            ui.painter(),
            Rect::from_center_size(pos2(rect.left() + 15.0, rect.center().y), vec2(13.0, 13.0)),
            Icon::Search,
            if edit.has_focus() { palette.ink } else { palette.faint },
        );
        ui.add_space(8.0);
        let rows = self.rows();
        egui::ScrollArea::vertical()
            .id_salt("api-tree")
            .auto_shrink([false, false])
            .max_height((ui.available_height() - 50.0).max(60.0))
            .show_rows(ui, 29.0, rows.len(), |ui, range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for row in &rows[range] {
                    self.row(ui, row, &mut acts);
                }
            });
        for act in acts {
            self.act(act, &ui.ctx().clone());
        }
    }

    fn row(&self, ui: &mut egui::Ui, row: &Row, acts: &mut Vec<Act>) {
        let palette = design::colors(ui.ctx());
        let sense = if matches!(row, Row::Gap | Row::Empty) { Sense::hover() } else { Sense::click() };
        let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 29.0), sense);
        let active = matches!(row, Row::Request(i, _) if self.library.active == Some(self.library.requests[*i].id));
        let hot = sense.senses_click() && (response.hovered() || response.has_focus());
        if active || hot {
            ui.painter().rect_filled(rect.shrink2(vec2(0.0, 1.0)), 7, if active { palette.selected } else { palette.hover });
        }
        let cy = rect.center().y;
        let chevron = |open: bool| {
            let c = pos2(rect.left() + 11.0, cy);
            let points = if open {
                vec![c + vec2(-3.0, -1.5), c + vec2(0.0, 1.5), c + vec2(3.0, -1.5)]
            } else {
                vec![c + vec2(-1.5, -3.0), c + vec2(1.5, 0.0), c + vec2(-1.5, 3.0)]
            };
            ui.painter().line(points, Stroke::new(1.3_f32, palette.faint));
        };
        let request_line = |request: &Request, left: f32, right: f32, color: Color32| {
            ui.painter().text(pos2(left, cy), Align2::LEFT_CENTER, short_method(&request.method), design::bold_font(9.5), method_color(ui.ctx(), &request.method));
            let font = if active { design::medium_font(13.0) } else { design::font(13.0) };
            paint_text(ui, pos2(left + 37.0, cy), &request.title(), font, color, right - left - 37.0);
        };
        match row {
            Row::Gap => {}
            Row::Empty => {
                let text = if self.filter.trim().is_empty() { "Chưa có request nào." } else { "Không tìm thấy request." };
                paint_text(ui, pos2(rect.left() + 10.0, cy), text, design::font(13.0), palette.muted, rect.width() - 14.0);
            }
            Row::Folder(at) => {
                let folder = &self.library.folders[*at];
                chevron(!folder.closed);
                design::paint_icon(ui.painter(), Rect::from_center_size(pos2(rect.left() + 28.0, cy), vec2(14.0, 14.0)), Icon::Folder, palette.muted);
                paint_text(ui, pos2(rect.left() + 41.0, cy), &folder.name, design::medium_font(13.0), palette.ink, rect.width() - 49.0);
                if response.clicked() {
                    acts.push(Act::Toggle(folder.id));
                }
                response.context_menu(|ui| {
                    ui.set_min_width(170.0);
                    if menu(ui, "Request mới trong thư mục") {
                        acts.push(Act::New(Some(folder.id)));
                    }
                    if menu(ui, "Đổi tên") {
                        acts.push(Act::Rename(Item::Folder(folder.id)));
                    }
                    if menu(ui, "Xoá thư mục") {
                        acts.push(Act::Delete(Item::Folder(folder.id)));
                    }
                });
            }
            Row::Request(at, nested) => {
                let request = &self.library.requests[*at];
                let left = rect.left() + if *nested { 24.0 } else { 9.0 };
                let waiting = self.exchanges.get(&request.id).is_some_and(|e| e.pending.is_some());
                request_line(request, left, rect.right() - if waiting { 22.0 } else { 8.0 }, palette.ink);
                if waiting {
                    ui.painter().circle_filled(pos2(rect.right() - 11.0, cy), 3.0, palette.accent);
                }
                if response.clicked() {
                    acts.push(Act::Open(request.id));
                }
                if response.double_clicked() {
                    acts.push(Act::Rename(Item::Request(request.id)));
                }
                response.context_menu(|ui| {
                    ui.set_min_width(170.0);
                    self.request_menu(ui, request, acts);
                });
            }
            Row::History => {
                chevron(self.library.history_open);
                paint_text(ui, pos2(rect.left() + 22.0, cy), "Lịch sử gửi", design::medium_font(12.5), palette.muted, rect.width() - 30.0);
                if response.clicked() {
                    acts.push(Act::ToggleHistory);
                }
                response.context_menu(|ui| {
                    if menu(ui, "Xoá lịch sử") {
                        acts.push(Act::ClearHistory);
                    }
                });
            }
            Row::Past(at) => {
                let past = &self.library.history[*at];
                let status = if past.status == 0 { "lỗi".to_owned() } else { past.status.to_string() };
                ui.painter().text(pos2(rect.right() - 8.0, cy), Align2::RIGHT_CENTER, status, design::medium_font(11.0), status_color(ui.ctx(), past.status));
                request_line(&past.request, rect.left() + 9.0, rect.right() - 38.0, palette.muted);
                if response.clicked() {
                    acts.push(Act::Past(*at));
                }
                response.on_hover_text(format!("{}\n{} · {}", past.request.url, ago(past.at), view::duration(Duration::from_millis(past.millis))));
            }
        }
    }

    fn request_menu(&self, ui: &mut egui::Ui, request: &Request, acts: &mut Vec<Act>) {
        if menu(ui, "Copy cURL") {
            acts.push(Act::CopyCurl(request.id));
        }
        if menu(ui, "Nhân bản") {
            acts.push(Act::Duplicate(request.id));
        }
        if menu(ui, "Đổi tên") {
            acts.push(Act::Rename(Item::Request(request.id)));
        }
        if !self.library.folders.is_empty() {
            ui.menu_button(egui::RichText::new("Chuyển vào").size(13.0), |ui| {
                ui.set_min_width(150.0);
                if request.folder.is_some() && menu(ui, "Ngoài thư mục") {
                    acts.push(Act::Move(request.id, None));
                }
                for folder in self.library.folders.iter().filter(|f| request.folder != Some(f.id)) {
                    if menu(ui, &folder.name) {
                        acts.push(Act::Move(request.id, Some(folder.id)));
                    }
                }
            });
        }
        if menu(ui, "Xoá") {
            acts.push(Act::Delete(Item::Request(request.id)));
        }
    }

    // ---- main area ---------------------------------------------------------

    pub fn show(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let url_id = egui::Id::new("api-url");
        if self.dialog.is_none() {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::O)) {
                self.open_import();
            }
            // A cURL command pasted into the address bar, or with no field
            // focused, becomes a request. Taken before the text field, which
            // would flatten the line breaks.
            let focus = ctx.memory(|m| m.focused());
            if focus.is_none_or(|f| f == url_id) {
                let pasted = ctx.input(|i| {
                    i.events.iter().find_map(|e| match e {
                        egui::Event::Paste(text) if curl::is_curl(text) => Some(text.clone()),
                        _ => None,
                    })
                });
                if let Some(text) = pasted {
                    ctx.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Paste(_))));
                    if let Err(e) = self.import(&text) {
                        self.tell(Feedback::Error, e);
                    }
                }
            }
        }
        let palette = design::colors(ctx);
        let mut acts = Vec::new();
        egui::TopBottomPanel::top("api-tabs")
            .frame(Frame::new().fill(palette.canvas).inner_margin(Margin::symmetric(12, 8)))
            .show_separator_line(true)
            .show_inside(ui, |ui| self.tab_strip(ui, &mut acts));
        for act in acts {
            self.act(act, ctx);
        }
        match self.library.active {
            Some(id) if self.library.request(id).is_some() => self.request_view(ui, ctx, id, url_id),
            _ => self.home(ui, ctx),
        }
        self.dialogs(ctx);
        self.show_notice(ctx);
    }

    fn tab_strip(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Act>) {
        let palette = design::colors(ui.ctx());
        ui.horizontal(|ui| {
            ui.set_min_height(30.0);
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let shown = self.library.show_curl;
                let text = design::medium("</> cURL", 12.5).color(if shown { palette.accent } else { palette.muted });
                let mut button = egui::Button::new(text).min_size(vec2(0.0, 28.0)).frame_when_inactive(shown);
                if shown {
                    button = button.fill(palette.accent_soft).stroke(Stroke::NONE);
                }
                if ui.add(button).on_hover_text("Hiện lệnh cURL của request đang mở").clicked() {
                    self.library.show_curl = !shown;
                    self.touch();
                }
                let count = self.library.vars.iter().filter(|v| !v.off && !v.key.is_empty()).count();
                let label = if count == 0 { "Biến".to_owned() } else { format!("Biến ({count})") };
                if ui.add(design::quiet(label)).on_hover_text("Giá trị dùng chung, ví dụ {{baseUrl}}").clicked() {
                    acts.push(Act::Variables);
                }
                if design::icon_button(ui, Icon::Plus, "Request mới", true).clicked() {
                    acts.push(Act::New(None));
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    egui::ScrollArea::horizontal()
                        .id_salt("api-tab-scroll")
                        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                for id in &self.library.open {
                                    if let Some(request) = self.library.request(*id) {
                                        self.tab(ui, request, acts);
                                    }
                                }
                            });
                        });
                });
            });
        });
    }

    fn tab(&self, ui: &mut egui::Ui, request: &Request, acts: &mut Vec<Act>) {
        let palette = design::colors(ui.ctx());
        let active = self.library.active == Some(request.id);
        let title = request.title();
        let font = if active { design::medium_font(13.0) } else { design::font(13.0) };
        // Looked up first: the font lock below must not be held while reading the theme.
        let color = method_color(ui.ctx(), &request.method);
        let method = ui.fonts(|f| f.layout_no_wrap(short_method(&request.method).to_owned(), design::bold_font(9.5), color));
        let lead = 12.0 + method.size().x + 7.0;
        let text_width = ui.fonts(|f| f.layout_no_wrap(title.clone(), font.clone(), palette.ink).size().x);
        let width = (lead + text_width + 32.0).clamp(96.0, 220.0);
        let (rect, response) = ui.allocate_exact_size(vec2(width, 30.0), Sense::click());
        let close_rect = Rect::from_center_size(pos2(rect.right() - 15.0, rect.center().y), vec2(20.0, 20.0));
        let close = ui.interact(close_rect, ui.id().with(("api-close", request.id)), Sense::click());
        let hovered = response.hovered() || close.hovered();
        crate::db::paint_tab(ui, rect, active, hovered);
        ui.painter().galley(pos2(rect.left() + 12.0, rect.center().y - method.size().y / 2.0), method, palette.ink);
        paint_text(ui, pos2(rect.left() + lead, rect.center().y), &title, font, if active { palette.ink } else { palette.muted }, width - lead - 28.0);
        if active || hovered {
            if close.hovered() {
                ui.painter().rect_filled(close_rect, 5, palette.hover);
            }
            design::paint_icon(ui.painter(), close_rect.shrink(5.0), Icon::Close, if close.hovered() { palette.ink } else { palette.faint });
        }
        // Bring a newly opened tab into view.
        let last = egui::Id::new("api-last-tab");
        if active && ui.data(|d| d.get_temp::<u64>(last)) != Some(request.id) {
            ui.data_mut(|d| d.insert_temp(last, request.id));
            response.scroll_to_me(None);
        }
        if close.clicked() || response.middle_clicked() {
            acts.push(Act::Close(request.id));
        } else if response.clicked() {
            acts.push(Act::Open(request.id));
        }
        response.context_menu(|ui| {
            ui.set_min_width(170.0);
            self.request_menu(ui, request, acts);
        });
        if !request.url.is_empty() {
            response.on_hover_text(format!("{} {}", request.method, request.url));
        }
    }

    fn home(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let palette = design::colors(ctx);
        let mut act = None;
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() * 0.5 - 130.0).max(20.0));
            let (rect, _) = ui.allocate_exact_size(vec2(64.0, 64.0), Sense::hover());
            ui.painter().rect_filled(rect, 18, palette.accent_soft);
            design::paint_icon(ui.painter(), rect.shrink(10.0), Icon::Api, palette.accent);
            ui.add_space(10.0);
            ui.label(design::headline("Gọi thử một API", 20.0));
            ui.label(design::note(keys("Dán lệnh cURL bằng Ctrl+V ngay tại đây, hoặc tạo request trống.")));
            ui.add_space(8.0);
            ui.allocate_ui_with_layout(vec2(280.0, design::CONTROL), Layout::left_to_right(Align::Center), |ui| {
                ui.set_width(280.0);
                if ui.add(design::primary(ctx, "Dán cURL").min_size(vec2(136.0, design::CONTROL))).clicked() {
                    act = Some(Act::Import);
                }
                if ui.add(design::secondary("Request mới").min_size(vec2(136.0, design::CONTROL))).clicked() {
                    act = Some(Act::New(None));
                }
            });
        });
        if let Some(act) = act {
            self.act(act, ctx);
        }
    }

    fn show_notice(&mut self, ctx: &egui::Context) {
        let Some((kind, text, since)) = self.notice.clone() else { return };
        // Confirmations leave by themselves; problems wait to be read.
        let limit = Duration::from_secs(4);
        if !matches!(kind, Feedback::Error) {
            match limit.checked_sub(since.elapsed()) {
                Some(left) => ctx.request_repaint_after(left),
                None => {
                    self.notice = None;
                    return;
                }
            }
        }
        egui::Area::new(egui::Id::new("api-notice"))
            .order(egui::Order::Foreground)
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -22.0))
            .show(ctx, |ui| {
                design::panel(ctx).shadow(design::soft_shadow()).inner_margin(Margin::same(4)).show(ui, |ui| {
                    ui.set_max_width(520.0);
                    if design::feedback(ui, kind, &text, true) {
                        self.notice = None;
                    }
                });
            });
    }

    // ---- dialogs -----------------------------------------------------------

    fn dialogs(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.dialog.take() else { return };
        let modal = |name: &str| {
            egui::Modal::new(egui::Id::new(("api-dialog", name))).frame(design::dialog(ctx)).backdrop_color(design::backdrop())
        };
        let mut close = false;
        let title = |ui: &mut egui::Ui, text: &str, close: &mut bool| {
            ui.horizontal(|ui| {
                ui.label(design::headline(text, 18.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    *close |= design::icon_button(ui, Icon::Close, "Đóng · Esc", true).clicked();
                });
            });
        };
        let should_close = match &mut dialog {
            Dialog::Import { text, error, opened } => {
                let mut import = false;
                let shown = modal("import").show(ctx, |ui| {
                    ui.set_width(600.0_f32.min(ctx.screen_rect().width() - 100.0));
                    title(ui, "Dán lệnh cURL", &mut close);
                    ui.label(design::note("Nhận lệnh copy từ Chrome, Postman hoặc tài liệu API (bash, CMD, PowerShell)."));
                    import = ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter));
                    let pasted = ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Paste(_))));
                    let empty = text.is_empty();
                    let edit = egui::ScrollArea::vertical()
                        .max_height(260.0)
                        .show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(text)
                                    .font(egui::FontId::monospace(12.5))
                                    .hint_text("curl 'https://api.example.com/users' -H 'Authorization: Bearer …'")
                                    .margin(Margin::same(10))
                                    .desired_rows(10)
                                    .desired_width(f32::INFINITY),
                            )
                        })
                        .inner;
                    if !*opened {
                        *opened = true;
                        edit.request_focus();
                    }
                    if edit.changed() {
                        *error = None;
                        // Pasting a complete command is all there is to do.
                        import |= pasted && empty && curl::is_curl(text);
                    }
                    if let Some(error) = error {
                        design::feedback(ui, Feedback::Error, error, false);
                    }
                    ui.add_space(4.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        import |= ui
                            .add_enabled(!text.trim().is_empty(), design::primary(ctx, "Tạo request"))
                            .on_hover_text(keys("Ctrl+Enter"))
                            .clicked();
                        close |= ui.add(design::secondary("Huỷ").min_size(vec2(84.0, design::CONTROL))).clicked();
                    });
                });
                if import {
                    match self.import(text) {
                        Ok(()) => close = true,
                        Err(e) => *error = Some(e),
                    }
                }
                shown.should_close()
            }
            Dialog::Variables => {
                let mut changed = false;
                let shown = modal("variables").show(ctx, |ui| {
                    ui.set_width(560.0_f32.min(ctx.screen_rect().width() - 100.0));
                    title(ui, "Biến dùng chung", &mut close);
                    ui.label(design::note("Viết {{tên}} trong URL, header, token hoặc body. Khi gửi, Map AI thay bằng giá trị ở đây."));
                    ui.add_space(6.0);
                    egui::ScrollArea::vertical().max_height(340.0).show(ui, |ui| {
                        changed = view::pairs(ui, "api-vars", &mut self.library.vars, "baseUrl", "https://api.example.com");
                    });
                    ui.add_space(6.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        close |= ui.add(design::primary(ctx, "Xong")).clicked();
                    });
                });
                if changed {
                    self.touch();
                }
                shown.should_close()
            }
            Dialog::Rename { item, name, opened } => {
                let mut save = false;
                let shown = modal("rename").show(ctx, |ui| {
                    ui.set_width(380.0);
                    title(ui, if matches!(item, Item::Folder(_)) { "Tên thư mục" } else { "Đổi tên request" }, &mut close);
                    ui.add_space(4.0);
                    let output = egui::TextEdit::singleline(name)
                        .char_limit(120)
                        .margin(Margin::symmetric(12, 9))
                        .desired_width(f32::INFINITY)
                        .show(ui);
                    if !*opened {
                        *opened = true;
                        output.response.request_focus();
                        let mut state = output.state;
                        state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                            egui::text::CCursor::new(0),
                            egui::text::CCursor::new(name.chars().count()),
                        )));
                        state.store(ctx, output.response.id);
                    }
                    save = output.response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.add_space(6.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        save |= ui.add_enabled(!name.trim().is_empty(), design::primary(ctx, "Lưu")).clicked();
                        close |= ui.add(design::secondary("Huỷ").min_size(vec2(84.0, design::CONTROL))).clicked();
                    });
                });
                if save && !name.trim().is_empty() {
                    let name = name.trim().to_owned();
                    match *item {
                        Item::Request(id) => {
                            if let Some(r) = self.library.requests.iter_mut().find(|r| r.id == id) {
                                r.name = name;
                            }
                        }
                        Item::Folder(id) => {
                            if let Some(f) = self.library.folders.iter_mut().find(|f| f.id == id) {
                                f.name = name;
                            }
                        }
                    }
                    self.touch();
                    close = true;
                }
                shown.should_close()
            }
            Dialog::Delete(item) => {
                let item = *item;
                let text = match item {
                    Item::Request(id) => format!("Xoá request “{}”?", self.library.request(id).map(Request::title).unwrap_or_default()),
                    Item::Folder(id) => {
                        let name = self.library.folders.iter().find(|f| f.id == id).map(|f| f.name.as_str()).unwrap_or_default();
                        let count = self.library.requests.iter().filter(|r| r.folder == Some(id)).count();
                        format!("Xoá thư mục “{name}” và {count} request bên trong?")
                    }
                };
                let mut confirmed = false;
                let shown = modal("delete").show(ctx, |ui| {
                    ui.set_width(380.0);
                    title(ui, "Xoá", &mut close);
                    ui.add_space(2.0);
                    ui.label(text);
                    ui.add_space(8.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        confirmed = ui.add(design::primary(ctx, "Xoá")).clicked() || ui.input(|i| i.key_pressed(egui::Key::Enter));
                        close |= ui.add(design::secondary("Huỷ").min_size(vec2(84.0, design::CONTROL))).clicked();
                    });
                });
                if confirmed {
                    self.remove(item);
                    close = true;
                }
                shown.should_close()
            }
        };
        if !close && !should_close {
            self.dialog = Some(dialog);
        }
    }

    /// Dev builds only: sample data for screenshots.
    #[cfg(debug_assertions)]
    pub fn debug_start(&mut self, spec: &str, ctx: &egui::Context) {
        self.writable = false;
        if spec == "home" {
            return;
        }
        let base = spec.to_owned();
        self.library.vars = vec![Pair::new("baseUrl", base)];
        let folder = self.library.next();
        self.library.folders.push(model::Folder { id: folder, name: "Bán hàng".into(), closed: false });
        for (method, url, folder) in [
            ("GET", "{{baseUrl}}/api/don-hang?page=1&size=20", Some(folder)),
            ("DELETE", "{{baseUrl}}/api/don-hang/15", Some(folder)),
            ("PATCH", "{{baseUrl}}/api/kho", None),
        ] {
            let mut request = Request { method: method.into(), url: url.into(), folder, ..Default::default() };
            request.params_from_url();
            self.library.add(request);
        }
        let _ = self.import("curl -X PUT '{{baseUrl}}/api/mdm_hh' -H 'Content-Type: application/json' -H 'X-Trace: 1' -d '{\"ma\": \"mdm01\", \"ten\": \"INOX cuộn 304\", \"dvt\": \"KG\", \"gia\": 125000.5, \"ma_nhan_hang\": null, \"kho\": [\"HN\", \"HCM\"]}'");
        self.library.show_curl = true;
        if let Some(id) = self.library.active {
            if let Some(r) = self.library.requests.iter_mut().find(|r| r.id == id) {
                r.body.text = json::pretty(&r.body.text);
            }
            self.send(id, ctx);
        }
    }
}

fn ago(at: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    match now.saturating_sub(at) {
        0..=59 => "Vừa xong".into(),
        s @ 60..=3599 => format!("{} phút trước", s / 60),
        s @ 3600..=86399 => format!("{} giờ trước", s / 3600),
        s => format!("{} ngày trước", s / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(ctx: &egui::Context, api: &mut Workspace, events: Vec<egui::Event>) -> egui::FullOutput {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1080.0, 740.0))),
            events,
            ..Default::default()
        };
        ctx.run(input, |ctx| {
            api.poll(ctx);
            egui::SidePanel::left("side").exact_width(224.0).show(ctx, |ui| api.sidebar(ui));
            egui::CentralPanel::default().show(ctx, |ui| api.show(ui, ctx));
        })
    }

    fn workspace(name: &str) -> (egui::Context, Workspace, PathBuf) {
        let root = std::env::temp_dir().join(format!("mapai-api-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let ctx = egui::Context::default();
        design::configure(&ctx);
        let api = Workspace::new(&root);
        (ctx, api, root)
    }

    fn reply(text: String) -> http::Reply {
        let pretty = json::is_valid(&text).then(|| json::pretty(&text));
        http::Reply {
            status: 200,
            reason: "OK".into(),
            headers: vec![("content-type".into(), "application/json".into())],
            body: text.clone().into_bytes(),
            lang: if pretty.is_some() { model::Lang::Json } else { model::Lang::Text },
            pretty,
            text: Some(text),
            wire: 10,
            first_byte: Duration::from_millis(3),
            total: Duration::from_millis(1500),
            final_url: Some("http://x/y".into()),
            cut: Some("Thử".into()),
        }
    }

    #[test]
    fn pasting_curl_creates_a_request_that_is_saved_and_reopened() {
        let (ctx, mut api, root) = workspace("paste");
        frame(&ctx, &mut api, vec![]);
        let command = "curl 'https://x.vn/a?p=1' \\\n  -H 'X-A: 1' \\\n  --data-raw '{\"ten\":\"Sơn Hà\"}'";
        frame(&ctx, &mut api, vec![egui::Event::Paste("chữ thường".into())]);
        assert!(api.library.requests.is_empty());
        frame(&ctx, &mut api, vec![egui::Event::Paste(command.into())]);
        assert_eq!(api.library.requests.len(), 1);
        // The same paste into the address bar of a blank tab fills that tab.
        api.act(Act::New(None), &ctx);
        frame(&ctx, &mut api, vec![]);
        frame(&ctx, &mut api, vec![]);
        assert!(ctx.memory(|m| m.has_focus(egui::Id::new("api-url"))));
        frame(&ctx, &mut api, vec![egui::Event::Paste(command.into())]);
        assert_eq!(api.library.requests.len(), 2);
        assert_eq!(api.library.requests[1].body.text, "{\"ten\":\"Sơn Hà\"}");
        assert_eq!(api.library.requests[1].method, "POST");
        // Ordinary text goes into the address bar as usual.
        api.act(Act::New(None), &ctx);
        frame(&ctx, &mut api, vec![]);
        frame(&ctx, &mut api, vec![]);
        frame(&ctx, &mut api, vec![egui::Event::Paste("http://a.vn/x?k=v".into())]);
        assert_eq!(api.library.requests[2].params, vec![Pair::new("k", "v")]);

        api.save();
        let again = Workspace::new(&root);
        assert_eq!(again.library.requests, api.library.requests);
        assert_eq!(again.library.active, api.library.active);
        // A damaged file is reported and never overwritten.
        std::fs::write(root.join("api.json"), "{hỏng").unwrap();
        let mut broken = Workspace::new(&root);
        broken.act(Act::New(None), &ctx);
        broken.save();
        assert_eq!(std::fs::read_to_string(root.join("api.json")).unwrap(), "{hỏng");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn every_screen_draws() {
        let (ctx, mut api, root) = workspace("draw");
        api.import("curl '{{baseUrl}}/a?p=1' -F a=1 -F 'f=@x.png'").unwrap();
        api.act(Act::NewFolder, &ctx);
        let id = api.library.active.unwrap();
        let folder = api.library.folders[0].id;
        api.act(Act::Move(id, Some(folder)), &ctx);
        api.library.show_curl = true;
        let request = api.library.requests[0].clone();
        api.library.remember(&request, 404, 12);
        api.library.history_open = true;
        for dialog in [
            Dialog::Import { text: "curl".into(), error: Some("lỗi".into()), opened: false },
            Dialog::Variables,
            Dialog::Rename { item: Item::Request(id), name: "a".into(), opened: false },
            Dialog::Delete(Item::Folder(folder)),
        ] {
            api.dialog = Some(dialog);
            frame(&ctx, &mut api, vec![]);
            assert!(api.dialog.is_some());
        }
        api.dialog = None;
        api.library.vars.push(Pair::new("baseUrl", "http://x"));
        for section in [Section::Params, Section::Auth, Section::Headers, Section::Options] {
            api.section = section;
            frame(&ctx, &mut api, vec![]);
        }
        api.section = Section::Body;
        for kind in [model::BodyKind::None, model::BodyKind::Raw, model::BodyKind::Form, model::BodyKind::Multipart, model::BodyKind::File] {
            api.library.requests[0].body.kind = kind;
            api.touch();
            frame(&ctx, &mut api, vec![]);
        }
        for kind in [model::AuthKind::Bearer, model::AuthKind::Basic, model::AuthKind::Header] {
            api.section = Section::Auth;
            api.library.requests[0].auth.kind = kind;
            frame(&ctx, &mut api, vec![]);
        }
        // Small and large responses, formatted and raw, with search.
        let big = format!("[{}]", (0..12_000).map(|i| format!("{{\"id\":{i},\"t\":\"Vật tư\"}}")).collect::<Vec<_>>().join(","));
        assert!(big.len() > code::LARGE);
        for text in ["{\"t\":\"Vật tư\"}".to_owned(), big, "x".into(), String::new()] {
            let find = Find { query: "vật".into(), ..Default::default() };
            let has = text.contains("Vật");
            api.exchanges.insert(id, Exchange { result: Some(Ok(reply(text))), find: Some(find), ..Default::default() });
            for raw in [false, true] {
                api.exchanges.get_mut(&id).unwrap().raw = raw;
                frame(&ctx, &mut api, vec![]);
                frame(&ctx, &mut api, vec![]);
            }
            let exchange = api.exchanges.get_mut(&id).unwrap();
            assert!(!has || exchange.find.as_ref().unwrap().query == "vật");
            exchange.headers = true;
            frame(&ctx, &mut api, vec![]);
        }
        let failure = http::Failure { text: "x".into(), certificate: true, elapsed: Duration::ZERO };
        api.exchanges.insert(id, Exchange { result: Some(Err(failure)), ..Default::default() });
        frame(&ctx, &mut api, vec![]);
        api.remove(Item::Folder(folder));
        frame(&ctx, &mut api, vec![]);
        assert!(api.library.requests.is_empty() && api.library.active.is_none());
        let _ = std::fs::remove_dir_all(root);
    }
}
