use crate::{design, provider::Provider, run, usage};
use eframe::egui;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::{self, Write},
    net::{IpAddr, UdpSocket},
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};

const WINDOW: u64 = 5 * 3600;
const RETENTION: u64 = 30 * 24 * 3600;

pub fn supported(provider: Provider) -> bool {
    matches!(provider, Provider::Claude | Provider::Codex)
}

pub fn account_key(provider: Provider, email: &str) -> String {
    format!(
        "{:x}",
        Sha256::digest(format!(
            "{}:{}",
            provider.label(),
            email.trim().to_lowercase()
        ))
    )
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub struct Quota {
    reset: u64,
    used: f64,
    observed: u64,
}

impl Quota {
    pub fn from_report(report: &usage::Report) -> Option<Self> {
        let row = report.windows.iter().find(|row| row.account_session)?;
        Some(Self {
            reset: row.reset?,
            used: 100.0 - row.left?,
            observed: usage::now(),
        })
    }
}

#[derive(Default, Deserialize, Serialize)]
struct Device {
    name: String,
    ip: Option<IpAddr>,
    tokens: BTreeMap<u64, u64>,
    quotas: BTreeMap<u64, Quota>,
}

impl Device {
    fn add(&mut self, event: Sample) {
        match event {
            Sample::Tokens(at, tokens) => {
                let entry = self.tokens.entry(at).or_default();
                *entry = entry.saturating_add(tokens);
            }
            Sample::Quota(quota) => {
                self.quotas.insert(quota.reset, quota);
                while self.quotas.len() > 2 {
                    self.quotas.pop_first();
                }
            }
        }
        self.tokens = self
            .tokens
            .split_off(&usage::now().saturating_sub(RETENTION));
    }

    fn read(path: &Path) -> io::Result<Self> {
        json_read(path)
    }
}

fn json_read<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<T> {
    let file = fs::File::open(path)?;
    if file.metadata()?.len() > 8 * 1024 * 1024 {
        return Err(io::Error::other("Tệp thống kê quá lớn."));
    }
    serde_json::from_reader(io::BufReader::new(file)).map_err(io::Error::other)
}

fn json_write(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let temporary = path.with_extension(format!("{}.pending", random_id()?));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let write = serde_json::to_writer(&mut file, value)
        .map_err(io::Error::other)
        .and_then(|()| file.flush());
    drop(file);
    let result = write.and_then(|()| fs::rename(&temporary, path));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn random_id() -> io::Result<String> {
    let mut bytes = [0; 16];
    getrandom::getrandom(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

enum Sample {
    Tokens(u64, u64),
    Quota(Quota),
}

enum Job {
    Add(String, Sample),
    Folder(Option<PathBuf>),
    View(String),
}

struct Store {
    _lock: fs::File,
    local: PathBuf,
    shared: Option<PathBuf>,
    id: String,
    name: String,
    devices: HashMap<String, Device>,
}

impl Store {
    fn open(root: &Path) -> io::Result<Self> {
        let local = root.join("usage-by-device");
        fs::create_dir_all(&local)?;
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(local.join("device.lock"))?;
        lock.try_lock()
            .map_err(|error| io::Error::other(format!("Không mở được kho thống kê: {error}")))?;
        let id_path = local.join("device.json");
        let id: String = match json_read(&id_path) {
            Ok(id) => id,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let id = random_id()?;
                json_write(&id_path, &id)?;
                id
            }
            Err(error) => return Err(error),
        };
        if id.len() != 32 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(io::Error::other("Mã thiết bị không hợp lệ."));
        }
        let name = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .ok()
            .or_else(|| fs::read_to_string("/proc/sys/kernel/hostname").ok())
            .or_else(|| {
                let output = std::process::Command::new("hostname").output().ok()?;
                output
                    .status
                    .success()
                    .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
            })
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "Map AI".to_owned());
        let shared = match json_read(&local.join("folder.json")) {
            Ok(path) => path,
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        Ok(Self {
            _lock: lock,
            local,
            shared,
            id,
            name,
            devices: HashMap::new(),
        })
    }

    fn share_path(folder: &Path, account: &str) -> PathBuf {
        folder.join("Map AI Usage").join(account)
    }

    fn add(&mut self, account: &str, event: Sample) -> io::Result<()> {
        let path = self.local.join(format!("{account}.json"));
        if !self.devices.contains_key(account) {
            match Device::read(&path) {
                Ok(device) => self.devices.insert(account.to_owned(), device),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error),
            };
        }
        let device = self.devices.entry(account.to_owned()).or_default();
        device.name.clone_from(&self.name);
        device.ip = local_ip();
        device.add(event);
        json_write(&path, device)?;
        if let Some(folder) = &self.shared {
            Self::publish(folder, account, &self.id, device)?;
        }
        Ok(())
    }

    fn publish(folder: &Path, account: &str, id: &str, device: &Device) -> io::Result<()> {
        if !folder.is_dir() {
            return Err(io::Error::other(
                "Thư mục đồng bộ hiện không truy cập được.",
            ));
        }
        let folder = Self::share_path(folder, account);
        fs::create_dir_all(&folder)?;
        json_write(&folder.join(format!("{id}.json")), device)
    }

    fn set_folder(&mut self, folder: Option<PathBuf>) -> io::Result<()> {
        if let Some(folder) = &folder {
            for file in fs::read_dir(&self.local)? {
                let file = file?.path();
                if let Some(account) = device_file(&file, 64) {
                    Self::publish(folder, account, &self.id, &Device::read(&file)?)?;
                }
            }
        }
        json_write(&self.local.join("folder.json"), &folder)?;
        self.shared = folder;
        Ok(())
    }

    fn view(&self, account: &str) -> io::Result<View> {
        let mut devices = Vec::new();
        let mut warning = None;
        let local = self.local.join(format!("{account}.json"));
        match Device::read(&local) {
            Ok(device) => devices.push((self.id.clone(), device)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        if let Some(folder) = &self.shared {
            let path = Self::share_path(folder, account);
            // Retry publishing the latest local data after a share becomes available.
            if let Some((id, device)) = devices.first() {
                if let Err(error) = Self::publish(folder, account, id, device) {
                    warning = Some(error.to_string());
                }
            }
            match fs::read_dir(path) {
                Ok(files) => {
                    for file in files {
                        let file = file?;
                        if !file.file_type()?.is_file() {
                            continue;
                        }
                        let path = file.path();
                        if let Some(id) = device_file(&path, 32).filter(|id| *id != self.id) {
                            match Device::read(&path) {
                                Ok(device) => devices.push((id.to_owned(), device)),
                                Err(error) => warning = Some(error.to_string()),
                            }
                        }
                    }
                }
                Err(error) if error.kind() != io::ErrorKind::NotFound || !folder.is_dir() => {
                    warning = Some(error.to_string());
                }
                Err(_) => {}
            }
        }
        Ok(View::new(
            devices,
            self.shared.clone(),
            warning,
            usage::now(),
        ))
    }
}

fn device_file(path: &Path, length: usize) -> Option<&str> {
    let id = path.file_stem()?.to_str()?;
    (path.extension()? == "json"
        && id.len() == length
        && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
    .then_some(id)
}

fn local_ip() -> Option<IpAddr> {
    // UDP connect selects a local interface without sending a packet.
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    Some(socket.local_addr().ok()?.ip()).filter(|ip| !ip.is_unspecified())
}

struct WindowView {
    quota: Quota,
    rows: Vec<(String, u64)>,
}

struct View {
    current: Option<WindowView>,
    previous: Option<WindowView>,
    shared: Option<PathBuf>,
    warning: Option<String>,
}

impl View {
    fn new(
        devices: Vec<(String, Device)>,
        shared: Option<PathBuf>,
        warning: Option<String>,
        now: u64,
    ) -> Self {
        let mut quotas = BTreeMap::<u64, Quota>::new();
        for (_, device) in &devices {
            for (&reset, &quota) in &device.quotas {
                let existing = quotas.entry(reset).or_insert(quota);
                if quota.observed > existing.observed {
                    *existing = quota;
                }
            }
        }
        let active = quotas
            .values()
            .rev()
            .find(|quota| quota.reset > now && quota.reset.saturating_sub(WINDOW) <= now);
        let previous = quotas.values().rev().find(|quota| {
            // On an early reset, the new window starts before the old deadline.
            active.map_or(quota.reset <= now, |active| {
                let start = active.reset.saturating_sub(WINDOW);
                quota.reset < active.reset && (quota.reset <= start || quota.observed <= start)
            })
        });
        let active_start = active.map(|quota| quota.reset.saturating_sub(WINDOW));
        let window = |quota: &Quota, end: u64| {
            let start = quota.reset.saturating_sub(WINDOW);
            let mut rows = Vec::new();
            for (id, device) in &devices {
                let tokens = device
                    .tokens
                    .range(start..end.max(start))
                    .fold(0_u64, |sum, (_, tokens)| sum.saturating_add(*tokens));
                if tokens > 0 {
                    let ip = device.ip.map(|ip| format!(" · {ip}")).unwrap_or_default();
                    rows.push((format!("{} · {}{ip}", device.name, &id[..6]), tokens));
                }
            }
            rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            WindowView {
                quota: *quota,
                rows,
            }
        };
        Self {
            current: active.map(|quota| window(quota, now.saturating_add(1).min(quota.reset))),
            previous: previous
                .map(|quota| window(quota, active_start.unwrap_or(quota.reset).min(quota.reset))),
            shared,
            warning,
        }
    }
}

struct Selection {
    provider: Provider,
    profile: String,
    email: String,
    key: String,
}

type ViewReply = (String, Result<View, String>);

#[derive(Default)]
pub struct Panel {
    worker: Option<(mpsc::Sender<Job>, mpsc::Receiver<ViewReply>)>,
    selected: Option<Selection>,
    view: Option<View>,
    error: Option<String>,
    picker: Option<mpsc::Receiver<io::Result<Option<PathBuf>>>>,
    last_view: Option<Instant>,
    last_quota: Option<Instant>,
    quota_pending: Option<mpsc::Receiver<io::Result<usage::Report>>>,
    quota_error: Option<String>,
    previous: bool,
}

impl Panel {
    fn send(&mut self, root: &Path, ctx: &egui::Context, job: Job) {
        let (send, _) = self.worker.get_or_insert_with(|| {
            let (send, jobs) = mpsc::channel();
            let (reply, receive) = mpsc::channel();
            let root = root.to_owned();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let store = Store::open(&root).map_err(|error| error.to_string());
                let mut failure = None;
                let mut store = store;
                for job in jobs {
                    match job {
                        Job::Add(account, event) => {
                            if let Ok(store) = &mut store {
                                if let Err(error) = store.add(&account, event) {
                                    failure = Some(error.to_string());
                                }
                            }
                        }
                        Job::Folder(folder) => {
                            if let Ok(store) = &mut store {
                                failure = store
                                    .set_folder(folder)
                                    .err()
                                    .map(|error| error.to_string());
                            }
                        }
                        Job::View(account) => {
                            let view = store.as_ref().map_err(Clone::clone).and_then(|store| {
                                store
                                    .view(&account)
                                    .map(|mut view| {
                                        view.warning = failure.take().or(view.warning);
                                        view
                                    })
                                    .map_err(|error| error.to_string())
                            });
                            let _ = reply.send((account, view));
                            ctx.request_repaint();
                        }
                    }
                }
            });
            (send, receive)
        });
        let _ = send.send(job);
    }

    pub fn tokens(
        &mut self,
        root: &Path,
        ctx: &egui::Context,
        provider: Provider,
        email: &str,
        tokens: u64,
    ) {
        if tokens > 0 && supported(provider) {
            self.send(
                root,
                ctx,
                Job::Add(
                    account_key(provider, email),
                    Sample::Tokens(usage::now(), tokens),
                ),
            );
        }
    }

    pub fn quota(
        &mut self,
        root: &Path,
        ctx: &egui::Context,
        provider: Provider,
        email: &str,
        quota: Quota,
    ) {
        self.send(
            root,
            ctx,
            Job::Add(account_key(provider, email), Sample::Quota(quota)),
        );
    }

    pub fn is_open(&self) -> bool {
        self.selected.is_some()
    }

    pub fn open(&mut self, provider: Provider, profile: &str, email: &str) {
        self.selected = Some(Selection {
            provider,
            profile: profile.to_owned(),
            email: email.to_owned(),
            key: account_key(provider, email),
        });
        self.view = None;
        self.error = None;
        self.last_view = None;
        self.last_quota = None;
        self.previous = false;
        self.quota_pending = None;
        self.quota_error = None;
    }

    fn refresh(&mut self, root: &Path, ctx: &egui::Context) {
        if self.quota_pending.is_some() {
            return;
        }
        let Some(selected) = &self.selected else {
            return;
        };
        let (provider, profile) = (selected.provider, selected.profile.clone());
        let (send, receive) = mpsc::channel();
        self.quota_pending = Some(receive);
        self.last_quota = Some(Instant::now());
        self.quota_error = None;
        let root = root.to_owned();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = send.send(run::read_usage(&root, provider, &profile));
            ctx.request_repaint();
        });
    }

    pub fn show(&mut self, root: &Path, ctx: &egui::Context) {
        let Some(selected) = &self.selected else {
            return;
        };
        let (provider, email, key) = (
            selected.provider,
            selected.email.clone(),
            selected.key.clone(),
        );
        if self
            .last_quota
            .is_none_or(|last| last.elapsed() >= Duration::from_secs(120))
        {
            self.refresh(root, ctx);
        }
        if let Some(result) = self
            .picker
            .as_ref()
            .and_then(|picker| picker.try_recv().ok())
        {
            self.picker = None;
            match result {
                Ok(Some(path)) => {
                    self.send(root, ctx, Job::Folder(Some(path)));
                    self.last_view = None;
                }
                Ok(None) => {}
                Err(error) => self.error = Some(error.to_string()),
            }
        }
        if let Some(result) = self
            .quota_pending
            .as_ref()
            .and_then(|job| job.try_recv().ok())
        {
            self.quota_pending = None;
            match result {
                Ok(report) => {
                    if let Some(quota) = Quota::from_report(&report) {
                        self.quota(root, ctx, provider, &email, quota);
                        self.send(root, ctx, Job::View(key.clone()));
                    } else {
                        self.quota_error = Some(
                            "Nhà cung cấp chưa trả về hạn mức 5 giờ có thời điểm đặt lại.".into(),
                        );
                    }
                }
                Err(error) => self.quota_error = Some(error.to_string()),
            }
        }
        if self
            .last_view
            .is_none_or(|last| last.elapsed() >= Duration::from_secs(30))
        {
            self.send(root, ctx, Job::View(key.clone()));
            self.last_view = Some(Instant::now());
        }
        if let Some((_, receive)) = &self.worker {
            for (_, result) in receive.try_iter().filter(|(account, _)| account == &key) {
                match result {
                    Ok(view) => {
                        self.view = Some(view);
                        self.error = None;
                    }
                    Err(error) => self.error = Some(error),
                }
            }
        }
        ctx.request_repaint_after(Duration::from_secs(30));
        let mut close = false;
        let mut refresh = false;
        let mut choose = false;
        let mut disconnect = false;
        let modal = egui::Modal::new(egui::Id::new("usage-by-device"))
            .frame(design::dialog(ctx)).backdrop_color(design::backdrop())
            .show(ctx, |ui| {
                ui.set_width((ctx.screen_rect().width() - 40.0).clamp(300.0, 520.0));
                ui.horizontal(|ui| {
                    ui.label(design::headline("Phân tích sử dụng", 20.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        close = design::icon_button(ui, design::Icon::Close, "Đóng", true).clicked();
                        refresh = design::refresh_button(ui, "Làm mới", self.quota_pending.is_some()).clicked();
                    });
                });
                ui.label(design::note(format!("{} · {email}", provider.label())));
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.previous, false, "Kỳ hiện tại");
                    ui.selectable_value(&mut self.previous, true, "Kỳ trước");
                });
                design::divider(ui);
                if let Some(view) = &self.view {
                    egui::ScrollArea::vertical().max_height((ctx.screen_rect().height() - 335.0).max(100.0)).show(ui, |ui| {
                        let window = if self.previous { &view.previous } else { &view.current };
                        if let Some(window) = window {
                            ui.label(design::headline(format!("Tài khoản đã dùng {:.1}% hạn mức 5 giờ", window.quota.used), 15.0));
                            if self.previous {
                                ui.label(design::note("Mức dùng ở lần đo cuối của kỳ trước."));
                            } else {
                                ui.label(design::note(usage::reset_label(Some(window.quota.reset), usage::now())));
                            }
                            let total = window.rows.iter().fold(0_u64, |sum, (_, n)| sum.saturating_add(*n));
                            if total == 0 {
                                ui.label(design::note("Chưa ghi nhận token Map AI trong kỳ này."));
                            } else {
                                for (device, tokens) in &window.rows {
                                    ui.horizontal(|ui| {
                                        ui.label(device);
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            ui.label(format!("{tokens} token · {:.1}%", 100.0 * *tokens as f64 / total as f64));
                                        });
                                    });
                                }
                            }
                        } else {
                            ui.label(design::note("Chưa có số liệu hạn mức cho kỳ này."));
                        }
                    });
                    ui.label(design::note("% theo máy tính trên tổng token Map AI ghi nhận. Hạn mức tài khoản có thể gồm cả hoạt động ngoài Map AI."));
                    if let Some(warning) = &view.warning {
                        ui.label(design::note("Có lỗi đọc hoặc đồng bộ thống kê.")).on_hover_text(warning);
                    }
                    design::divider(ui);
                    ui.horizontal(|ui| {
                        choose = ui.add_enabled(self.picker.is_none(), design::secondary("Thư mục đồng bộ…")).clicked();
                        if view.shared.is_some() {
                            disconnect = ui.add(design::quiet("Ngắt đồng bộ")).clicked();
                        }
                    });
                    if let Some(folder) = &view.shared {
                        ui.add(egui::Label::new(design::note(folder.display().to_string())).truncate())
                            .on_hover_text(folder.display().to_string());
                    } else {
                        ui.label(design::note("Chọn cùng một thư mục chia sẻ trên các máy để gom thống kê. Dữ liệu chia sẻ gồm tên máy, IP cục bộ và số đếm sử dụng."));
                    }
                } else if self.error.is_none() {
                    ui.spinner();
                }
                if let Some(error) = &self.error {
                    ui.label(design::note(error));
                }
                if let Some(error) = &self.quota_error {
                    ui.label(design::note("Chưa cập nhật được hạn mức 5 giờ.")).on_hover_text(error);
                }
            });
        if close || modal.should_close() {
            self.selected = None;
        } else if choose {
            let (send, receive) = mpsc::channel();
            self.picker = Some(receive);
            let ctx = ctx.clone();
            run::choose_path(run::Picker::Folder, move |result| {
                let _ = send.send(result);
                ctx.request_repaint();
            });
        } else if disconnect {
            self.send(root, ctx, Job::Folder(None));
            self.send(root, ctx, Job::View(key));
        } else if refresh {
            self.refresh(root, ctx);
            self.send(root, ctx, Job::View(key));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_two_devices_and_uses_the_last_snapshot_for_each_period() {
        let root = std::env::temp_dir().join(format!("mach-usage-test-{}", std::process::id()));
        let shared = root.join("shared");
        fs::create_dir_all(&shared).unwrap();
        let mut first = Store::open(&root.join("first")).unwrap();
        let mut second = Store::open(&root.join("second")).unwrap();
        first.set_folder(Some(shared.clone())).unwrap();
        second.set_folder(Some(shared)).unwrap();
        assert_ne!(first.id, second.id);
        let key = account_key(Provider::Codex, "test@example.com");
        let now = usage::now();
        let previous = Quota {
            reset: now - 100,
            used: 92.0,
            observed: now - 101,
        };
        let current = Quota {
            reset: now + WINDOW - 100,
            used: 12.0,
            observed: now,
        };
        first.add(&key, Sample::Quota(previous)).unwrap();
        second.add(&key, Sample::Quota(current)).unwrap();
        first.add(&key, Sample::Tokens(now - 101, 700)).unwrap();
        second.add(&key, Sample::Tokens(now - 100, 400)).unwrap();
        first.add(&key, Sample::Tokens(now, 100)).unwrap();

        let view = first.view(&key).unwrap();
        let current = view.current.unwrap();
        assert_eq!(current.quota.used, 12.0);
        assert_eq!(
            current.rows.iter().map(|row| row.1).collect::<Vec<_>>(),
            [400, 100]
        );
        let previous = view.previous.unwrap();
        assert_eq!(previous.quota.used, 92.0);
        assert_eq!(previous.rows[0].1, 700);
        assert!(first
            .view(&account_key(Provider::Claude, "test@example.com"))
            .unwrap()
            .current
            .is_none());
        drop(first);
        drop(second);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn early_reset_does_not_count_the_same_tokens_in_both_windows() {
        let now = 100_000;
        let mut device = Device::default();
        for (reset, observed) in [(now + 500, now - 150), (now + WINDOW - 100, now)] {
            device.quotas.insert(
                reset,
                Quota {
                    reset,
                    observed,
                    used: 50.0,
                },
            );
        }
        device.tokens.extend([(now - 101, 300), (now - 100, 200)]);
        let view = View::new(vec![("123456".into(), device)], None, None, now);
        assert_eq!(view.current.unwrap().rows[0].1, 200);
        assert_eq!(view.previous.unwrap().rows[0].1, 300);
    }
}
