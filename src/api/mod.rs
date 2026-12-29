//! API workspace: a small, fast client for trying HTTP APIs. Paste a cURL
//! command, press send, read the response, copy the cURL back out.
//! Everything saves itself to `api.json` in the app data folder.

mod checks;
mod code;
mod cookies;
mod curl;
mod http;
mod json;
mod model;
mod postman;
mod snippet;
mod table;
mod view;

use crate::design::{self, Feedback, Icon};
use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, Frame, Layout, Margin, Rect, Sense, Stroke};
use model::{Item, Library, Pair, Request, Spot};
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
    tab: ReplyTab,
    outcomes: Vec<checks::Outcome>,
    find: Option<Find>,
    cache: code::Cache,
    /// Line starts of the shown text; the flag is `raw`.
    lines: Option<(bool, Vec<usize>)>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ReplyTab {
    #[default]
    Body,
    Cookies,
    Headers,
    Tests,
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
    Docs,
    #[default]
    Params,
    Auth,
    Headers,
    Body,
    Tests,
    Settings,
}

enum Target {
    /// Row of the multipart table of a request.
    Field(u64, usize),
    Body(u64),
    /// Save the response of a request.
    Save(u64),
    /// A cURL or Postman file to read.
    Import,
    /// Write a folder, or everything, as a Postman collection.
    Export(Option<u64>),
}

enum Dialog {
    Import { text: String, error: Option<String>, opened: bool },
    /// The environment being edited; None = shared variables.
    Variables(Option<u64>),
    Cookies,
    Rename { item: Item, name: String, opened: bool },
    Delete(Item),
}

enum Act {
    New(Option<u64>),
    Open(u64),
    Close(u64),
    Duplicate(u64),
    CopyCurl(u64),
    Place(Item, Spot),
    Rename(Item),
    Delete(Item),
    NewFolder(Option<u64>),
    CloseOthers(Option<u64>),
    Export(Option<u64>),
    Environment(Option<u64>),
    Cookies,
    ShowCode,
    Toggle(u64),
    ToggleHistory,
    Past(usize),
    ClearHistory,
    Import,
    Variables,
}

enum Row {
    /// Index and depth.
    Folder(usize, usize),
    Request(usize, usize),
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
    code: snippet::Kind,
    snippet: Option<(u64, u64, snippet::Kind, Result<String, String>)>,
    code_cache: code::Cache,
    body_cache: code::Cache,
    variables_cache: code::Cache,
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

fn folder_menu(ui: &mut egui::Ui, id: u64, acts: &mut Vec<Act>) {
    if menu(ui, "Request mới") {
        acts.push(Act::New(Some(id)));
    }
    if menu(ui, "Thư mục con mới") {
        acts.push(Act::NewFolder(Some(id)));
    }
    if menu(ui, "Đổi tên") {
        acts.push(Act::Rename(Item::Folder(id)));
    }
    if menu(ui, "Xuất ra Postman") {
        acts.push(Act::Export(Some(id)));
    }
    if menu(ui, "Xoá thư mục") {
        acts.push(Act::Delete(Item::Folder(id)));
    }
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
            code: snippet::Kind::Bash,
            snippet: None,
            code_cache: code::Cache::default(),
            body_cache: code::Cache::default(),
            variables_cache: code::Cache::default(),
            picks: mpsc::channel(),
            focus_url: false,
            split: 0.48,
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
            let (outcomes, values) = result.as_ref().map(|reply| checks::run(&pending.request, reply)).unwrap_or_default();
            let cookies = result.as_ref().map(|reply| reply.cookies.clone()).unwrap_or_default();
            finished.push((pending.request.clone(), status, time.as_millis() as u64, values, cookies));
            exchange.outcomes = outcomes;
            exchange.pending = None;
            exchange.lines = None;
            if let Some(find) = &mut exchange.find {
                find.done = None;
            }
            exchange.result = Some(result);
        }
        for (request, status, millis, values, cookies) in finished {
            self.library.remember(&request, status, millis);
            for (name, value) in values {
                self.library.set_variable(&name, value);
            }
            for cookie in cookies {
                cookies::store(&mut self.library.cookies, cookie);
            }
            self.touch();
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
            Target::Import => {
                let read = std::fs::read(&path).map_err(|e| format!("Không đọc được tệp: {e}"));
                match read.and_then(|data| self.import(&String::from_utf8_lossy(&data))) {
                    Ok(()) => self.dialog = None,
                    Err(e) => match &mut self.dialog {
                        Some(Dialog::Import { error, .. }) => *error = Some(e),
                        _ => self.tell(Feedback::Error, e),
                    },
                }
                return;
            }
            Target::Export(folder) => {
                match std::fs::write(&path, postman::write(&self.library, folder)) {
                    Ok(()) => self.tell(Feedback::Success, format!("Đã xuất {text}. Tệp có thể chứa token, mật khẩu.")),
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

    fn pick_save(&self, title: &str, name: &str, target: impl Fn() -> Target + Send + 'static, ctx: &egui::Context) {
        let sender = self.picks.0.clone();
        let ctx = ctx.clone();
        crate::run::save_path(title, name, move |path| {
            if let Ok(Some(path)) = path {
                let _ = sender.send((target(), path));
                ctx.request_repaint();
            }
        });
    }

    fn send(&mut self, id: u64, ctx: &egui::Context) {
        let Some(request) = self.library.request(id).cloned() else { return };
        if self.exchanges.get(&id).is_some_and(|e| e.pending.is_some()) {
            return;
        }
        let mut prepared = match model::prepare(&request, &self.library.active_vars()) {
            Ok(prepared) => prepared,
            Err(e) => return self.tell(Feedback::Error, e),
        };
        if let Some(jar) = &mut prepared.cookies {
            jar.clone_from(&self.library.cookies);
        }
        self.notice = None;
        let (sender, result) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = sender.send(http::send(prepared));
            ctx.request_repaint();
        });
        self.exchanges.entry(id).or_default().pending = Some(Pending { started: Instant::now(), result, request });
    }

    fn import_postman(&mut self, text: &str) -> Result<(), String> {
        let collection = match postman::read(text)? {
            postman::File::Environment(mut environment) => {
                environment.id = self.library.next();
                self.library.environment = Some(environment.id);
                self.tell(Feedback::Success, format!("Đã thêm môi trường “{}”.", environment.name));
                self.library.environments.push(environment);
                self.touch();
                return Ok(());
            }
            postman::File::Collection(collection) => collection,
        };
        let mut text = format!("Đã nhập {} request.", collection.requests.len());
        let (scripts, auths) = (collection.scripts, collection.auths);
        postman::insert(&mut self.library, collection);
        if scripts > 0 {
            text.push_str(&format!(" {scripts} chỗ có script không chạy được, hãy dùng mục Tests thay thế."));
        }
        if auths > 0 {
            text.push_str(&format!(" {auths} request dùng kiểu xác thực chưa hỗ trợ."));
        }
        self.tell(if scripts + auths > 0 { Feedback::Info } else { Feedback::Success }, text);
        self.touch();
        Ok(())
    }

    /// Creates a request from a cURL command and opens it. A blank open tab is
    /// reused. Postman files are accepted too.
    fn import(&mut self, text: &str) -> Result<(), String> {
        if postman::looks_like(text) {
            return self.import_postman(text);
        }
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

    fn curl_text(&self, id: u64) -> Result<String, String> {
        let request = self.library.request(id).ok_or("Request không còn tồn tại.")?;
        let shell = if self.code == snippet::Kind::Cmd { snippet::Kind::Cmd } else { snippet::Kind::Bash };
        Ok(snippet::write(&model::prepare(request, &self.library.active_vars())?, shell))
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
                    let copy = self.library.add(copy);
                    self.library.place(Item::Request(copy), Spot::After(Item::Request(id)));
                }
            }
            Act::CopyCurl(id) => {
                match self.curl_text(id) {
                    Ok(text) => {
                        ctx.copy_text(text);
                        self.tell(Feedback::Success, "Đã copy lệnh cURL.");
                    }
                    Err(e) => self.tell(Feedback::Error, e),
                }
                return;
            }
            Act::Place(item, spot) => {
                if !self.library.place(item, spot) {
                    return;
                }
            }
            Act::CloseOthers(keep) => {
                for id in self.library.open.clone().into_iter().filter(|id| Some(*id) != keep) {
                    self.act(Act::Close(id), ctx);
                }
            }
            Act::Export(folder) => {
                let name = folder.and_then(|id| self.library.folder(id)).map_or("Map AI", |f| f.name.as_str());
                let name: String = name.chars().map(|c| if r#"\/:*?"<>|"#.contains(c) || c.is_control() { '-' } else { c }).collect();
                self.pick_save("Xuất collection Postman", &format!("{name}.postman_collection.json"), move || Target::Export(folder), ctx);
                return;
            }
            Act::Environment(id) => self.library.environment = id,
            Act::Cookies => {
                self.dialog = Some(Dialog::Cookies);
                return;
            }
            Act::ShowCode => self.library.show_curl = !self.library.show_curl,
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
            Act::NewFolder(parent) => {
                let id = self.library.next();
                self.library.folders.push(model::Folder { id, name: "Thư mục mới".into(), closed: false, parent });
                if let Some(parent) = self.library.folders.iter_mut().find(|f| Some(f.id) == parent) {
                    parent.closed = false;
                }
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
                self.dialog = Some(Dialog::Variables(self.library.environment));
                return;
            }
        }
        self.touch();
    }

    /// Every request in a folder and the folders below it.
    fn inside(&self, folder: u64) -> Vec<u64> {
        let below = |r: &&Request| r.folder.is_some_and(|f| self.library.is_inside(f, folder));
        self.library.requests.iter().filter(below).map(|r| r.id).collect()
    }

    fn remove(&mut self, item: Item) {
        match item {
            Item::Request(id) => {
                self.library.remove(id);
                self.exchanges.remove(&id);
            }
            Item::Folder(id) => {
                let inside = self.inside(id);
                for request in inside {
                    self.library.remove(request);
                    self.exchanges.remove(&request);
                }
                let gone: Vec<u64> = self.library.folders.iter().map(|f| f.id).filter(|f| self.library.is_inside(*f, id)).collect();
                self.library.folders.retain(|f| !gone.contains(&f.id));
            }
        }
        self.touch();
    }

    // ---- sidebar -----------------------------------------------------------

    fn hit(request: &Request, query: &str) -> bool {
        query.is_empty() || request.title().to_lowercase().contains(query) || request.url.to_lowercase().contains(query)
    }

    /// Adds what is in `parent`: folders first, then requests. `all` skips the
    /// filter because a folder above matches it.
    fn branch(&self, parent: Option<u64>, depth: usize, query: &str, all: bool, rows: &mut Vec<Row>) {
        for (at, folder) in self.library.folders.iter().enumerate().filter(|(_, f)| f.parent == parent) {
            let named = all || folder.name.to_lowercase().contains(query);
            let start = rows.len();
            rows.push(Row::Folder(at, depth));
            if !folder.closed || !query.is_empty() {
                self.branch(Some(folder.id), depth + 1, query, named, rows);
            }
            if rows.len() == start + 1 && !named {
                rows.pop();
            }
        }
        let requests = self.library.requests.iter().enumerate();
        rows.extend(requests.filter(|(_, r)| r.folder == parent && (all || Self::hit(r, query))).map(|(at, _)| Row::Request(at, depth)));
    }

    fn rows(&self) -> Vec<Row> {
        let query = self.filter.trim().to_lowercase();
        let mut rows = Vec::new();
        self.branch(None, 0, &query, false, &mut rows);
        if rows.is_empty() {
            rows.push(Row::Empty);
        }
        if !self.library.history.is_empty() {
            rows.push(Row::Gap);
            rows.push(Row::History);
            if self.library.history_open {
                rows.extend((0..self.library.history.len()).filter(|i| Self::hit(&self.library.history[*i].request, &query)).map(Row::Past));
            }
        }
        rows
    }

    pub fn sidebar(&mut self, ui: &mut egui::Ui) {
        let palette = design::colors(ui.ctx());
        let mut acts = Vec::new();
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            ui.label(design::headline("API", 17.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let more = design::icon_button(ui, Icon::More, "Thêm", true);
                egui::Popup::menu(&more).width(210.0).show(|ui| {
                    if menu(ui, "Xuất tất cả ra Postman") {
                        acts.push(Act::Export(None));
                    }
                    if menu(ui, "Môi trường và biến") {
                        acts.push(Act::Variables);
                    }
                    if menu(ui, "Cookies") {
                        acts.push(Act::Cookies);
                    }
                });
                if design::icon_button(ui, Icon::FolderPlus, "Thư mục mới", true).clicked() {
                    acts.push(Act::NewFolder(None));
                }
            });
        });
        ui.add_space(15.0);
        if design::primary_row(ui, Icon::Plus, "Request mới").clicked() {
            acts.push(Act::New(None));
        }
        if design::nav_row(ui, Icon::Upload, "Import", false).on_hover_text(keys("cURL hoặc collection Postman · Ctrl+O")).clicked() {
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
        let mut claimed = false;
        let tree = egui::ScrollArea::vertical()
            .id_salt("api-tree")
            .auto_shrink([false, false])
            .max_height((ui.available_height() - 50.0).max(60.0))
            .show_rows(ui, 29.0, rows.len(), |ui, range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for row in &rows[range] {
                    claimed |= self.row(ui, row, &mut acts);
                }
                // Keep moving while something is held near the top or bottom.
                if egui::DragAndDrop::has_payload_of_type::<Item>(ui.ctx()) {
                    if let Some(at) = ui.input(|i| i.pointer.latest_pos()).filter(|at| ui.clip_rect().contains(*at)) {
                        let (top, bottom) = (at.y - ui.clip_rect().top(), ui.clip_rect().bottom() - at.y);
                        let speed = (24.0 - top).max(0.0) - (24.0 - bottom).max(0.0);
                        if speed != 0.0 {
                            ui.scroll_with_delta(vec2(0.0, speed * 0.4));
                            ui.ctx().request_repaint();
                        }
                    }
                }
            });
        self.dragging(ui, tree.inner_rect, claimed, &mut acts);
        for act in acts {
            self.act(act, &ui.ctx().clone());
        }
    }

    /// Follows a held item: its name beside the pointer, and the empty area of
    /// the list as the way out of every folder.
    fn dragging(&self, ui: &egui::Ui, area: Rect, claimed: bool, acts: &mut Vec<Act>) {
        let ctx = ui.ctx();
        let Some(item) = egui::DragAndDrop::payload::<Item>(ctx) else { return };
        let Some(at) = ctx.input(|i| i.pointer.latest_pos()) else { return };
        let palette = design::colors(ctx);
        ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
        if !claimed && area.contains(at) {
            ui.painter().rect_stroke(area, 7, Stroke::new(1.0_f32, palette.accent.gamma_multiply(0.6)), egui::StrokeKind::Inside);
            if ctx.input(|i| i.pointer.any_released()) {
                egui::DragAndDrop::clear_payload(ctx);
                acts.push(Act::Place(*item, Spot::Into(None)));
                return;
            }
        }
        let name = match *item {
            Item::Request(id) => self.library.request(id).map(|r| format!("{}  {}", r.method, r.title())),
            Item::Folder(id) => self.library.folder(id).map(|f| f.name.clone()),
        };
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("api-drag")));
        let mut job = egui::text::LayoutJob::simple_singleline(name.unwrap_or_default(), design::medium_font(12.5), palette.ink);
        job.wrap = egui::text::TextWrapping::truncate_at_width(220.0);
        let galley = ctx.fonts(|f| f.layout_job(job));
        let rect = Rect::from_min_size(at + vec2(12.0, 8.0), galley.size() + vec2(20.0, 10.0));
        painter.rect(rect, 7, palette.card, Stroke::new(1.0_f32, palette.accent), egui::StrokeKind::Inside);
        painter.galley(rect.min + vec2(10.0, 5.0), galley, palette.ink);
    }

    /// Where a held item would land on this row, by pointer height.
    fn spot(&self, held: Item, over: Item, rect: Rect, y: f32) -> Spot {
        let share = (y - rect.top()) / rect.height();
        match (held, over) {
            (Item::Request(_), Item::Folder(id)) => Spot::Into(Some(id)),
            (Item::Folder(_), Item::Request(id)) => Spot::Into(self.library.request(id).and_then(|r| r.folder)),
            (Item::Folder(_), Item::Folder(id)) if (0.28..=0.72).contains(&share) => Spot::Into(Some(id)),
            _ if share < 0.5 => Spot::Before(over),
            _ => Spot::After(over),
        }
    }

    /// True when a held item is over this row.
    fn row(&self, ui: &mut egui::Ui, row: &Row, acts: &mut Vec<Act>) -> bool {
        let palette = design::colors(ui.ctx());
        let item = match row {
            Row::Request(at, _) => Some(Item::Request(self.library.requests[*at].id)),
            Row::Folder(at, _) => Some(Item::Folder(self.library.folders[*at].id)),
            _ => None,
        };
        let sense = match row {
            Row::Gap | Row::Empty => Sense::hover(),
            _ if item.is_some() => Sense::click_and_drag(),
            _ => Sense::click(),
        };
        // Keyed by item, so a drag survives the list changing under it.
        let (rect, response) = match item {
            Some(item) => {
                let (_, rect) = ui.allocate_space(vec2(ui.available_width(), 29.0));
                let id = match item {
                    Item::Request(id) => ("api-row", 0, id),
                    Item::Folder(id) => ("api-row", 1, id),
                };
                (rect, ui.interact(rect, egui::Id::new(id), sense))
            }
            None => ui.allocate_exact_size(vec2(ui.available_width(), 29.0), sense),
        };
        let active = matches!(row, Row::Request(i, _) if self.library.active == Some(self.library.requests[*i].id));
        let held = egui::DragAndDrop::payload::<Item>(ui.ctx());
        let menu_id = response.id.with("more");
        let menu_open = egui::Popup::is_id_open(ui.ctx(), menu_id);
        let over = ui.rect_contains_pointer(rect);
        let hot = held.is_none() && sense.senses_click() && (over || response.has_focus() || menu_open);
        if active || hot {
            ui.painter().rect_filled(rect.shrink2(vec2(0.0, 1.0)), 7, if active { palette.selected } else { palette.hover });
        }
        // Actions at the end of the row, shown under the pointer.
        let mut end = rect.right() - 8.0;
        let mut more = None;
        if let Some(item) = item.filter(|_| hot) {
            let mut button = |icon: Icon, id: egui::Id, tip: &str| {
                let at = Rect::from_center_size(pos2(end - 8.0, rect.center().y), vec2(22.0, 22.0));
                end -= 23.0;
                let response = ui.interact(at, id, Sense::click());
                if response.hovered() {
                    ui.painter().rect_filled(at, 5, palette.border);
                }
                design::paint_icon(ui.painter(), at.shrink(4.0), icon, if response.hovered() { palette.ink } else { palette.muted });
                response.on_hover_text(tip)
            };
            more = Some(button(Icon::More, response.id.with("more-button"), "Thêm thao tác"));
            if let Item::Folder(id) = item {
                if button(Icon::Plus, response.id.with("add"), "Request mới trong thư mục").clicked() {
                    acts.push(Act::New(Some(id)));
                }
            }
        }
        let mut claimed = false;
        if let Some(item) = item {
            response.dnd_set_drag_payload(item);
            if let (Some(held), true) = (response.dnd_hover_payload::<Item>(), over) {
                claimed = true;
                let y = ui.input(|i| i.pointer.latest_pos()).map_or(rect.center().y, |p| p.y);
                let spot = self.spot(*held, item, rect, y);
                if *held != item {
                    let pen = Stroke::new(2.0_f32, palette.accent);
                    match spot {
                        Spot::Into(_) if matches!(item, Item::Folder(_)) => {
                            ui.painter().rect(rect.shrink(1.0), 7, palette.accent.gamma_multiply(0.14), Stroke::new(1.3_f32, palette.accent), egui::StrokeKind::Inside);
                        }
                        Spot::Before(_) => {
                            ui.painter().hline(rect.x_range(), rect.top() + 1.0, pen);
                        }
                        _ => {
                            ui.painter().hline(rect.x_range(), rect.bottom() - 1.0, pen);
                        }
                    }
                }
                if response.dnd_release_payload::<Item>().is_some() {
                    acts.push(Act::Place(*held, spot));
                }
            }
        }
        let cy = rect.center().y;
        let chevron = |open: bool, left: f32| {
            let c = pos2(left, cy);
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
            Row::Folder(at, depth) => {
                let folder = &self.library.folders[*at];
                let left = rect.left() + *depth as f32 * 14.0;
                chevron(!folder.closed || !self.filter.trim().is_empty(), left + 11.0);
                design::paint_icon(ui.painter(), Rect::from_center_size(pos2(left + 28.0, cy), vec2(14.0, 14.0)), Icon::Folder, palette.muted);
                paint_text(ui, pos2(left + 41.0, cy), &folder.name, design::medium_font(13.0), palette.ink, end - left - 41.0);
                if response.clicked() {
                    acts.push(Act::Toggle(folder.id));
                }
                if let Some(more) = more {
                    egui::Popup::menu(&more).id(menu_id).width(200.0).show(|ui| folder_menu(ui, folder.id, acts));
                }
                response.context_menu(|ui| {
                    ui.set_min_width(200.0);
                    folder_menu(ui, folder.id, acts);
                });
            }
            Row::Request(at, depth) => {
                let request = &self.library.requests[*at];
                let left = rect.left() + 9.0 + *depth as f32 * 14.0;
                let waiting = self.exchanges.get(&request.id).is_some_and(|e| e.pending.is_some());
                request_line(request, left, end - if waiting { 14.0 } else { 0.0 }, palette.ink);
                if waiting {
                    ui.painter().circle_filled(pos2(end - 4.0, cy), 3.0, palette.accent);
                }
                if response.clicked() {
                    acts.push(Act::Open(request.id));
                }
                if response.double_clicked() {
                    acts.push(Act::Rename(Item::Request(request.id)));
                }
                if let Some(more) = more {
                    egui::Popup::menu(&more).id(menu_id).width(180.0).show(|ui| self.request_menu(ui, request, acts));
                }
                response.context_menu(|ui| {
                    ui.set_min_width(170.0);
                    self.request_menu(ui, request, acts);
                });
            }
            Row::History => {
                chevron(self.library.history_open, rect.left() + 11.0);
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
        claimed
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
                    acts.push(Act::Place(Item::Request(request.id), Spot::Into(None)));
                }
                for folder in self.library.folders.iter().filter(|f| request.folder != Some(f.id)) {
                    if menu(ui, &self.library.trail(Some(folder.id)).join(" / ")) {
                        acts.push(Act::Place(Item::Request(request.id), Spot::Into(Some(folder.id))));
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
            if let Some(id) = self.library.active {
                if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::W)) {
                    self.act(Act::Close(id), ctx);
                }
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::T)) {
                self.act(Act::New(None), ctx);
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
        ui.horizontal(|ui| {
            ui.set_min_height(30.0);
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.environment_picker(ui, acts);
                if design::icon_button(ui, Icon::Plus, &keys("Request mới · Ctrl+T"), true).clicked() {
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

    fn environment_picker(&self, ui: &mut egui::Ui, acts: &mut Vec<Act>) {
        let palette = design::colors(ui.ctx());
        let chosen = self.library.environments.iter().find(|e| Some(e.id) == self.library.environment);
        let mut name: String = chosen.map_or("Không có môi trường", |e| e.name.as_str()).chars().take(24).collect();
        name.push_str("  ▾");
        let text = design::medium(name, 12.5).color(if chosen.is_some() { palette.ink } else { palette.muted });
        let button = ui.add(egui::Button::new(text).min_size(vec2(0.0, 28.0))).on_hover_text("Bộ biến đang dùng, ví dụ Dev hoặc Production");
        egui::Popup::menu(&button).width(220.0).show(|ui| {
            let none = ui.add(design::quiet("Không có môi trường").selected(chosen.is_none()));
            if none.clicked() {
                acts.push(Act::Environment(None));
            }
            for environment in &self.library.environments {
                let selected = self.library.environment == Some(environment.id);
                if ui.add(design::quiet(&environment.name).selected(selected)).clicked() {
                    acts.push(Act::Environment(Some(environment.id)));
                }
            }
            ui.separator();
            if menu(ui, "Quản lý môi trường và biến…") {
                acts.push(Act::Variables);
            }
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
            if menu(ui, "Đóng các tab khác") {
                acts.push(Act::CloseOthers(Some(request.id)));
            }
            if menu(ui, "Đóng tất cả tab") {
                acts.push(Act::CloseOthers(None));
            }
            ui.separator();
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
            design::paint_icon(ui.painter(), rect.shrink(4.0), Icon::Api, palette.accent);
            ui.add_space(10.0);
            ui.label(design::headline("Gọi thử một API", 20.0));
            ui.label(design::note(keys("Dán lệnh cURL bằng Ctrl+V ngay tại đây, hoặc import collection từ Postman.")));
            ui.add_space(8.0);
            ui.allocate_ui_with_layout(vec2(280.0, design::CONTROL), Layout::left_to_right(Align::Center), |ui| {
                ui.set_width(280.0);
                if ui.add(design::primary(ctx, "Import").min_size(vec2(136.0, design::CONTROL))).clicked() {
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
        let limit = Duration::from_secs(if matches!(kind, Feedback::Info) { 12 } else { 4 });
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
                let mut choose = false;
                let shown = modal("import").show(ctx, |ui| {
                    ui.set_width(600.0_f32.min(ctx.screen_rect().width() - 100.0));
                    title(ui, "Import", &mut close);
                    ui.label(design::note("Dán lệnh cURL, hoặc chọn tệp collection / environment xuất từ Postman (JSON)."));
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
                        import |= pasted && empty && (curl::is_curl(text) || postman::looks_like(text));
                    }
                    if let Some(error) = error {
                        design::feedback(ui, Feedback::Error, error, false);
                    }
                    ui.add_space(4.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        import |= ui
                            .add_enabled(!text.trim().is_empty(), design::primary(ctx, "Import"))
                            .on_hover_text(keys("Ctrl+Enter"))
                            .clicked();
                        close |= ui.add(design::secondary("Huỷ").min_size(vec2(84.0, design::CONTROL))).clicked();
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| choose = ui.add(design::secondary("Chọn tệp…")).clicked());
                    });
                });
                if choose {
                    self.pick(Target::Import, ctx);
                }
                if import {
                    match self.import(text) {
                        Ok(()) => close = true,
                        Err(e) => *error = Some(e),
                    }
                }
                shown.should_close()
            }
            Dialog::Variables(chosen) => {
                let mut changed = false;
                let palette = design::colors(ctx);
                let shown = modal("variables").show(ctx, |ui| {
                    ui.set_width(820.0_f32.min(ctx.screen_rect().width() - 80.0));
                    title(ui, "Môi trường và biến", &mut close);
                    ui.label(design::note("Viết {{tên}} trong URL, header, token hoặc body. Biến của môi trường đang chọn được ưu tiên hơn biến dùng chung."));
                    ui.add_space(6.0);
                    let height = 360.0_f32.min(ctx.screen_rect().height() - 260.0).max(140.0);
                    ui.horizontal_top(|ui| {
                        ui.allocate_ui_with_layout(vec2(180.0, height), Layout::top_down(Align::Min), |ui| {
                            ui.set_width(180.0);
                            ui.spacing_mut().item_spacing.y = 2.0;
                            if design::section_row(ui, Icon::Grid, "Biến dùng chung", chosen.is_none()).clicked() {
                                *chosen = None;
                            }
                            egui::ScrollArea::vertical().id_salt("api-envs").max_height(height - 80.0).show(ui, |ui| {
                                for environment in &self.library.environments {
                                    let short: String = environment.name.chars().take(18).collect();
                                    if design::section_row(ui, Icon::Folder, &short, *chosen == Some(environment.id)).clicked() {
                                        *chosen = Some(environment.id);
                                    }
                                }
                            });
                            if design::nav_row(ui, Icon::Plus, "Môi trường mới", false).clicked() {
                                let id = self.library.next();
                                self.library.environments.push(model::Environment { id, name: "Môi trường mới".into(), vars: Vec::new() });
                                *chosen = Some(id);
                                changed = true;
                            }
                        });
                        ui.add_space(8.0);
                        ui.allocate_ui_with_layout(vec2(ui.available_width(), height), Layout::top_down(Align::Min), |ui| {
                            let mut remove = None;
                            let index = self.library.environments.iter().position(|e| Some(e.id) == *chosen);
                            let (salt, vars) = match index {
                                Some(at) => {
                                    let environment = &mut self.library.environments[at];
                                    ui.horizontal(|ui| {
                                        let width = (ui.available_width() - 230.0).max(100.0);
                                        changed |= ui
                                            .add(egui::TextEdit::singleline(&mut environment.name).char_limit(60).margin(Margin::symmetric(10, 7)).desired_width(width))
                                            .changed();
                                        if self.library.environment == Some(environment.id) {
                                            ui.label(design::medium("Đang dùng", 12.5).color(palette.success));
                                        } else if ui.add(design::secondary("Dùng bộ này")).clicked() {
                                            self.library.environment = Some(environment.id);
                                            changed = true;
                                        }
                                        if ui.add(design::quiet("Xoá")).clicked() {
                                            remove = Some(at);
                                        }
                                    });
                                    (format!("env-{}", environment.id), &mut environment.vars)
                                }
                                None => ("vars".to_owned(), &mut self.library.vars),
                            };
                            egui::ScrollArea::vertical().id_salt("api-env-vars").max_height(ui.available_height()).show(ui, |ui| {
                                changed |= table::pairs(ui, &salt, vars, ["Biến", "Giá trị"], ["baseUrl", "https://api.example.com"], true);
                            });
                            if let Some(at) = remove {
                                let gone = self.library.environments.remove(at);
                                if self.library.environment == Some(gone.id) {
                                    self.library.environment = None;
                                }
                                *chosen = None;
                                changed = true;
                            }
                        });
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
            Dialog::Cookies => {
                let mut changed = false;
                let palette = design::colors(ctx);
                let shown = modal("cookies").show(ctx, |ui| {
                    ui.set_width(700.0_f32.min(ctx.screen_rect().width() - 80.0));
                    title(ui, "Cookies", &mut close);
                    ui.label(design::note("Cookie máy chủ trả về được giữ lại và tự gửi kèm ở lần gọi sau."));
                    ui.add_space(6.0);
                    let mut remove = None;
                    egui::ScrollArea::vertical().max_height(340.0).show(ui, |ui| {
                        if self.library.cookies.is_empty() {
                            ui.label(design::note("Chưa có cookie nào."));
                        }
                        for (at, cookie) in self.library.cookies.iter_mut().enumerate() {
                            ui.push_id(at, |ui| {
                                ui.horizontal(|ui| {
                                    let (rect, response) = ui.allocate_exact_size(vec2(230.0, 34.0), Sense::hover());
                                    paint_text(ui, pos2(rect.left() + 4.0, rect.center().y - 8.0), &cookie.name, design::medium_font(13.0), palette.ink, 220.0);
                                    paint_text(ui, pos2(rect.left() + 4.0, rect.center().y + 8.0), &format!("{}{}", cookie.domain, cookie.path), design::font(11.5), palette.faint, 220.0);
                                    response.on_hover_text(format!(
                                        "{}{}{}",
                                        if cookie.secure { "Secure · " } else { "" },
                                        if cookie.http_only { "HttpOnly · " } else { "" },
                                        cookie.expires.map_or("Không có hạn".into(), |at| format!("Hết hạn {}", cookies::iso_time(Duration::from_secs(at)))),
                                    ));
                                    let width = (ui.available_width() - 44.0).max(80.0);
                                    changed |= ui
                                        .add(egui::TextEdit::singleline(&mut cookie.value).font(egui::FontId::monospace(12.5)).margin(Margin::symmetric(9, 7)).desired_width(width))
                                        .changed();
                                    if design::icon_button(ui, Icon::Close, "Xoá cookie", true).clicked() {
                                        remove = Some(at);
                                    }
                                });
                            });
                        }
                    });
                    if let Some(at) = remove {
                        self.library.cookies.remove(at);
                        changed = true;
                    }
                    ui.add_space(6.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        close |= ui.add(design::primary(ctx, "Xong")).clicked();
                        if ui.add_enabled(!self.library.cookies.is_empty(), design::secondary("Xoá hết")).clicked() {
                            self.library.cookies.clear();
                            changed = true;
                        }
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
                        let count = self.inside(id).len();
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
        // "address|section|dialog"
        let mut parts = spec.split('|');
        let base = parts.next().unwrap_or_default().to_owned();
        let env = self.library.next();
        self.library.environments.push(model::Environment { id: env, name: "Sonha API".into(), vars: vec![Pair::new("baseUrl", base)] });
        self.library.environment = Some(env);
        self.library.vars = vec![Pair::new("token", "abc")];
        let folder = self.library.next();
        self.library.folders.push(model::Folder { id: folder, name: "Bán hàng".into(), ..Default::default() });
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
        self.library.show_curl = spec.contains("|code");
        self.section = match parts.next() {
            Some("docs") => Section::Docs,
            Some("params") => Section::Params,
            Some("auth") => Section::Auth,
            Some("headers") => Section::Headers,
            Some("tests") => Section::Tests,
            Some("settings") => Section::Settings,
            _ => Section::Body,
        };
        self.dialog = match parts.next() {
            Some("vars") => Some(Dialog::Variables(Some(env))),
            Some("cookies") => Some(Dialog::Cookies),
            _ => None,
        };
        let sub = self.library.next();
        self.library.folders.push(model::Folder { id: sub, name: "Danh mục".into(), parent: Some(folder), ..Default::default() });
        if let Some(id) = self.library.active {
            self.library.place(Item::Request(id), Spot::Into(Some(sub)));
            if let Some(r) = self.library.requests.iter_mut().find(|r| r.id == id) {
                let check = |kind, target: &str, value: &str| model::Check { kind, target: target.into(), value: value.into(), off: false };
                r.checks = vec![check(model::CheckKind::Status, "", "2xx"), check(model::CheckKind::Json, "ok", "true")];
                r.captures = vec![Pair::new("token", "data.token")];
                r.docs = "Cập nhật một mã hàng.".into();
                if spec.contains("|graphql") {
                    r.body.kind = model::BodyKind::Graphql;
                    r.body.query = "query { hang(ma: \"mdm01\") { ten } }".into();
                }
            }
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

    pub(super) fn reply(text: String) -> http::Reply {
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
            cookies: vec![cookies::Cookie { name: "sid".into(), value: "1".into(), ..Default::default() }],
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
        api.act(Act::NewFolder(None), &ctx);
        let id = api.library.active.unwrap();
        let folder = api.library.folders[0].id;
        api.act(Act::Place(Item::Request(id), Spot::Into(Some(folder))), &ctx);
        api.library.cookies.push(cookies::Cookie { name: "a".into(), ..Default::default() });
        api.library.show_curl = true;
        let request = api.library.requests[0].clone();
        api.library.remember(&request, 404, 12);
        api.library.history_open = true;
        for dialog in [
            Dialog::Import { text: "curl".into(), error: Some("lỗi".into()), opened: false },
            Dialog::Variables(None),
            Dialog::Cookies,
            Dialog::Rename { item: Item::Request(id), name: "a".into(), opened: false },
            Dialog::Delete(Item::Folder(folder)),
        ] {
            api.dialog = Some(dialog);
            frame(&ctx, &mut api, vec![]);
            assert!(api.dialog.is_some());
        }
        api.dialog = None;
        api.library.vars.push(Pair::new("baseUrl", "http://x"));
        for section in [Section::Docs, Section::Params, Section::Auth, Section::Headers, Section::Tests, Section::Settings] {
            api.section = section;
            frame(&ctx, &mut api, vec![]);
        }
        api.section = Section::Body;
        for kind in [model::BodyKind::None, model::BodyKind::Raw, model::BodyKind::Form, model::BodyKind::Multipart, model::BodyKind::File, model::BodyKind::Graphql] {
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
            for tab in [ReplyTab::Headers, ReplyTab::Cookies, ReplyTab::Tests] {
                api.exchanges.get_mut(&id).unwrap().tab = tab;
                frame(&ctx, &mut api, vec![]);
            }
        }
        let failure = http::Failure { text: "x".into(), certificate: true, elapsed: Duration::ZERO };
        api.exchanges.insert(id, Exchange { result: Some(Err(failure)), ..Default::default() });
        frame(&ctx, &mut api, vec![]);
        api.remove(Item::Folder(folder));
        frame(&ctx, &mut api, vec![]);
        assert!(api.library.requests.is_empty() && api.library.active.is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn response_headers_line_up_with_their_values() {
        let (ctx, mut api, root) = workspace("headers");
        api.import("curl https://x.vn/a").unwrap();
        let id = api.library.active.unwrap();
        let long = "a".repeat(400);
        let mut reply = reply("x".into());
        reply.headers = [("server", "IIS"), ("x-long", long.as_str()), ("date", "Mon")].map(|(k, v)| (k.into(), v.into())).to_vec();
        api.exchanges.insert(id, Exchange { result: Some(Ok(reply)), tab: ReplyTab::Headers, ..Default::default() });
        frame(&ctx, &mut api, vec![]);
        let output = frame(&ctx, &mut api, vec![]);
        let place = |text: &str| {
            let found = output.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == text => Some(t.visual_bounding_rect()),
                _ => None,
            });
            found.unwrap_or_else(|| panic!("{text}"))
        };
        for (key, value) in [("server", "IIS"), ("x-long", long.as_str()), ("date", "Mon")] {
            assert!((place(key).top() - place(value).top()).abs() < 4.0, "{key}");
            assert!((place(value).left() - place("IIS").left()).abs() < 3.0, "{key}");
        }
        assert!(place("date").top() > place(&long).bottom() && place(&long).right() < 1080.0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn dragging_a_request_moves_it_into_a_folder_and_back_out() {
        let (ctx, mut api, root) = workspace("drag");
        api.act(Act::NewFolder(None), &ctx);
        api.dialog = None;
        let folder = api.library.folders[0].id;
        for url in ["http://x/one", "http://x/two"] {
            api.library.add(Request { url: url.into(), ..Default::default() });
        }
        let (one, two) = (api.library.requests[0].id, api.library.requests[1].id);
        frame(&ctx, &mut api, vec![]);
        frame(&ctx, &mut api, vec![]);
        let row = |ctx: &egui::Context, kind: i32, id: u64| ctx.read_response(egui::Id::new(("api-row", kind, id))).unwrap().rect;
        let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        let drag = |api: &mut Workspace, from: egui::Pos2, to: egui::Pos2| {
            frame(&ctx, api, vec![egui::Event::PointerMoved(from)]);
            frame(&ctx, api, vec![button(from, true)]);
            for step in [0.3, 0.7, 1.0] {
                frame(&ctx, api, vec![egui::Event::PointerMoved(from + (to - from) * step)]);
            }
            frame(&ctx, api, vec![button(to, false)]);
            frame(&ctx, api, vec![]);
            frame(&ctx, api, vec![]);
        };
        let target = row(&ctx, 1, folder).center();
        drag(&mut api, row(&ctx, 0, one).center(), target);
        assert_eq!(api.library.request(one).unwrap().folder, Some(folder));
        assert_eq!(api.library.request(two).unwrap().folder, None);
        // Above the request that is already inside.
        let target = row(&ctx, 0, one).center_top() + vec2(0.0, 4.0);
        drag(&mut api, row(&ctx, 0, two).center(), target);
        assert_eq!(api.library.requests.iter().map(|r| (r.id, r.folder)).collect::<Vec<_>>(), [(two, Some(folder)), (one, Some(folder))]);
        // Empty space below the list leads back out.
        let from = row(&ctx, 0, two).center();
        drag(&mut api, from, from + vec2(0.0, 200.0));
        assert_eq!(api.library.request(two).unwrap().folder, None);
        // A plain click still opens the request.
        api.library.active = Some(two);
        let at = row(&ctx, 0, one).center();
        frame(&ctx, &mut api, vec![egui::Event::PointerMoved(at)]);
        frame(&ctx, &mut api, vec![button(at, true)]);
        frame(&ctx, &mut api, vec![button(at, false)]);
        assert_eq!(api.library.active, Some(one));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_finished_login_fills_the_environment_and_cookies() {
        let (ctx, mut api, root) = workspace("capture");
        let env = api.library.next();
        api.library.environments.push(model::Environment { id: env, name: "Dev".into(), vars: vec![] });
        api.library.environment = Some(env);
        let id = api.library.add(Request { url: "http://x".into(), captures: vec![Pair::new("token", "t")], ..Default::default() });
        let (sender, result) = mpsc::channel();
        let request = api.library.request(id).unwrap().clone();
        assert!(sender.send(Ok(reply("{\"t\":\"abc\"}".into()))).is_ok());
        api.exchanges.entry(id).or_default().pending = Some(Pending { started: Instant::now(), result, request });
        frame(&ctx, &mut api, vec![]);
        assert_eq!(api.library.environments[0].vars, [Pair::new("token", "abc")]);
        assert_eq!(api.library.cookies.len(), 1);
        assert!(api.exchanges[&id].outcomes[0].ok);
        let _ = std::fs::remove_dir_all(root);
    }
}
