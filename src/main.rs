#![windows_subsystem = "windows"]
mod browser;
mod cli;
mod dialogs;
mod menus;
mod preview;
mod shell;
mod transfer;

use anyhow::{Context, Result};
use browser::*;
use dialogs::{PackOptions, UnpackOptions};
use plumezip::{
    engine::{Engine, needs_password},
    runtime::Runtime,
};
use serde::{Deserialize, Serialize};
use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
use slint::{
    CloseRequestResponse, ComponentHandle, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer,
    TimerMode,
};
use std::{
    cell::RefCell,
    collections::{BTreeSet, VecDeque},
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;
slint::include_modules!();

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Prefs {
    dark: Option<bool>,
    sidebar: bool,
    preview: bool,
    compact: bool,
    open_folder: bool,
    conflict: String,
}
impl Default for Prefs {
    fn default() -> Self {
        Self {
            dark: None,
            sidebar: true,
            preview: true,
            compact: false,
            open_folder: false,
            conflict: "rename".into(),
        }
    }
}
impl Prefs {
    fn path() -> Option<PathBuf> {
        std::env::var_os("LOCALAPPDATA")
            .map(|dir| PathBuf::from(dir).join("PlumeZip").join("preferences.toml"))
    }
    fn read() -> Self {
        let mut prefs: Self = Self::path()
            .and_then(|p| fs::read_to_string(p).ok())
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default();
        // Destructive choices are always scoped to one explicit operation.
        if prefs.conflict != "skip" {
            prefs.conflict = "rename".into();
        }
        prefs
    }
    fn save(&self) -> Result<()> {
        let Some(p) = Self::path() else { return Ok(()) };
        fs::create_dir_all(p.parent().unwrap())?;
        fs::write(p, toml::to_string(self)?)?;
        Ok(())
    }
    fn apply(&self, w: &MainWindow) {
        let dark = self.dark.unwrap_or_else(|| {
            winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
                .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
                .and_then(|k| k.get_value::<u32, _>("AppsUseLightTheme"))
                .unwrap_or(1)
                == 0
        });
        w.set_dark(dark);
        w.set_sidebar(self.sidebar);
        w.set_preview(self.preview);
        w.set_compact(self.compact);
        // Slint owns the top level HWND. Only change the active PlumeZip window.
        w.window().with_winit_window(|window| {
            use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(handle) = window.window_handle()
                && let RawWindowHandle::Win32(wnd) = handle.as_raw()
            {
                let hwnd = wnd.hwnd.get() as *mut std::ffi::c_void;
                let value = dark as i32;
                // SAFETY: borrowed window handle, valid BOOL and matching byte count.
                unsafe {
                    windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute(
                        hwnd,
                        20,
                        &value as *const _ as _,
                        4,
                    );
                }
            }
        });
    }
}

#[derive(Clone)]
enum Work {
    Open,
    Refresh,
    Create(PackOptions),
    Extract(UnpackOptions, Vec<String>),
    Test,
    Add(Vec<PathBuf>, String),
    Delete(Vec<String>),
    Rename(String, String),
    Export(Vec<String>, SendTo),
}
#[derive(Clone, Copy)]
enum SendTo {
    Clipboard,
    Drag,
    Nested,
    Viewer,
}
enum Output {
    Loaded(PathBuf, Index),
    Done,
    Export(TempDir, Vec<PathBuf>, SendTo),
}
impl Work {
    fn label(&self) -> &'static str {
        match self {
            Self::Open | Self::Refresh => "正在读取压缩包",
            Self::Create(_) => "正在压缩",
            Self::Extract(..) => "正在解压",
            Self::Test => "正在测试压缩包",
            Self::Add(..) => "正在添加",
            Self::Delete(_) => "正在删除",
            Self::Rename(..) => "正在重命名",
            Self::Export(..) => "正在准备文件",
        }
    }
    fn run(&self, e: &Engine, file: &Path) -> Result<Output> {
        let mut target = file.to_path_buf();
        match self {
            Self::Open | Self::Refresh => {}
            Self::Create(o) => {
                target = e.create(
                    &o.sources,
                    &o.dest,
                    &o.format,
                    o.level,
                    o.split_mb,
                    o.encrypt_names,
                )?;
            }
            Self::Extract(o, names) => {
                e.extract(file, &o.dest, names, &o.conflict)?;
                return Ok(Output::Done);
            }
            Self::Test => {
                e.test(file)?;
                return Ok(Output::Done);
            }
            Self::Add(paths, dir) => e.add(file, paths, dir)?,
            Self::Delete(paths) => e.delete(file, paths)?,
            Self::Rename(from, to) => e.rename(file, from, to)?,
            Self::Export(names, mode) => {
                anyhow::ensure!(!names.is_empty(), "请先选择文件");
                let dir = tempfile::Builder::new()
                    .prefix("PlumeZip-export-")
                    .tempdir()?;
                e.extract(file, dir.path(), names, "rename")?;
                let paths = names.iter().map(|n| dir.path().join(n)).collect();
                return Ok(Output::Export(dir, paths, *mode));
            }
        }
        let idx = Index::new(e.list(&target)?);
        Ok(Output::Loaded(target, idx))
    }
}
struct App {
    runtime: Arc<Runtime>,
    prefs: Prefs,
    b: Option<Browser>,
    secret: Option<String>,
    cp: Option<u32>,
    cancel: Arc<AtomicBool>,
    preview_cancel: Arc<AtomicBool>,
    previews: Vec<thread::JoinHandle<()>>,
    read_seq: u64,
    timer: Timer,
    toast: Timer,
    preview_timer: Timer,
    search_timer: Timer,
    drop_timer: Timer,
    drops: Vec<PathBuf>,
    exports: Vec<TempDir>,
    parents: Vec<(PathBuf, String, Option<String>, Option<u32>)>,
    quick: Option<String>,
    queue: VecDeque<PathBuf>,
    exit_after: bool,
    job: u64,
}
impl Drop for App {
    fn drop(&mut self) {
        self.preview_cancel.store(true, Ordering::Relaxed);
        for task in self.previews.drain(..) {
            let _ = task.join();
        }
    }
}
thread_local! {
    static INSTANCE:RefCell<Option<(App,slint::Weak<MainWindow>)>>=const {RefCell::new(None)};
}
fn using(f: impl FnOnce(&mut App, &MainWindow)) {
    INSTANCE.with(|a| {
        if let Ok(mut guard) = a.try_borrow_mut()
            && let Some((state, weak)) = guard.as_mut()
            && let Some(w) = weak.upgrade()
        {
            f(state, &w);
        }
    });
}
fn later(f: impl FnOnce(&mut App, &MainWindow) + 'static) {
    Timer::single_shot(Duration::ZERO, move || using(f));
}
fn message(title: &str, text: &str, error: bool) {
    let m = rfd::MessageDialog::new()
        .set_title(title)
        .set_description(text);
    if error {
        m.set_level(rfd::MessageLevel::Error).show();
    } else {
        m.show();
    }
}
fn confirm(title: &str, text: &str) -> bool {
    rfd::MessageDialog::new()
        .set_title(title)
        .set_description(text)
        .set_buttons(rfd::MessageButtons::YesNo)
        .show()
        == rfd::MessageDialogResult::Yes
}
fn failure(err: &anyhow::Error) {
    message("PlumeZip", &format!("{err:#}"), true);
}
fn show_dir(p: &Path) {
    if let Ok(path) = fs::canonicalize(p) {
        let clean = path.to_string_lossy();
        let plain = clean
            .strip_prefix(r"\\?\UNC\")
            .map(|s| format!(r"\\{s}"))
            .unwrap_or_else(|| clean.trim_start_matches(r"\\?\").to_owned());
        if let Some(win) = std::env::var_os("WINDIR") {
            let _ = Command::new(PathBuf::from(win).join("explorer.exe"))
                .arg(plain)
                .spawn();
        }
    }
}
fn absolute(p: PathBuf) -> PathBuf {
    std::path::absolute(&p).unwrap_or(p)
}
fn set_preview(w: &MainWindow, p: preview::Preview) {
    match p {
        preview::Preview::Text(t) => w.set_snippet(t.into()),
        preview::Preview::Image {
            data,
            width,
            height,
            dimensions,
        } => {
            w.set_dimensions(dimensions.into());
            w.set_picture(slint::Image::from_rgba8(
                SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&data, width, height),
            ));
        }
    }
}

impl App {
    fn new(runtime: Runtime) -> Self {
        Self {
            runtime: Arc::new(runtime),
            prefs: Prefs::read(),
            b: None,
            secret: None,
            cp: None,
            cancel: Default::default(),
            preview_cancel: Default::default(),
            previews: vec![],
            read_seq: 0,
            timer: Timer::default(),
            toast: Timer::default(),
            preview_timer: Timer::default(),
            search_timer: Timer::default(),
            drop_timer: Timer::default(),
            drops: vec![],
            exports: vec![],
            parents: vec![],
            quick: None,
            queue: VecDeque::new(),
            exit_after: false,
            job: 0,
        }
    }
    fn info(&self, w: &MainWindow, text: impl Into<SharedString>) {
        w.set_notice(text.into());
        self.toast
            .start(TimerMode::SingleShot, Duration::from_millis(3200), || {
                using(|_, w| w.set_notice("".into()))
            });
    }
    fn reset_preview(&mut self, w: &MainWindow) {
        self.preview_timer.stop();
        self.read_seq += 1;
        self.preview_cancel.store(true, Ordering::Relaxed);
        w.set_picture(Default::default());
        w.set_dimensions("".into());
        w.set_snippet("".into());
    }
    fn preview(&mut self, w: &MainWindow) {
        self.reset_preview(w);
        if !self.prefs.preview {
            return;
        }
        let Some(b) = self.b.as_ref() else { return };
        let Some(e) = b.chosen().filter(|e| {
            !e.dir && e.size <= 32 * 1024 * 1024 && preview::supported(Path::new(&e.path))
        }) else {
            return;
        };
        if e.encrypted && self.secret.is_none() {
            w.set_snippet("文件已加密，双击输入密码。".into());
            return;
        }
        let name = e.path.clone();
        let file = b.file.clone();
        self.preview_cancel = Default::default();
        let mut engine = Engine::new(self.runtime.exe.clone());
        engine.codepage = self.cp;
        engine.cancel = self.preview_cancel.clone();
        engine.password = self.secret.clone();
        let seq = self.read_seq;
        let runtime = self.runtime.clone();
        self.preview_timer.start(
            TimerMode::SingleShot,
            Duration::from_millis(165),
            move || {
                let (name, file, e, runtime) =
                    (name.clone(), file.clone(), engine.clone(), runtime.clone());
                let worker = thread::spawn(move || {
                    let _guard = runtime;
                    let read = || -> Result<preview::Preview> {
                        let dir = tempfile::tempdir()?;
                        e.extract(&file, dir.path(), std::slice::from_ref(&name), "skip")?;
                        preview::load(&dir.path().join(&name))
                    };
                    let result = read();
                    if e.cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let _ = slint::invoke_from_event_loop(move || {
                        using(|s, w| {
                            if s.read_seq == seq {
                                match result {
                                    Ok(p) => set_preview(w, p),
                                    Err(_) => {
                                        w.set_snippet("无法预览，解压后可用其他应用打开。".into())
                                    }
                                }
                            }
                        })
                    });
                });
                using(move |s, _| {
                    s.previews.retain(|j| !j.is_finished());
                    s.previews.push(worker);
                });
            },
        );
    }
    fn start(&mut self, w: &MainWindow, kind: Work) {
        let Some(b) = self.b.as_ref() else {
            return;
        };
        self.submit(w, kind, b.file.clone(), self.secret.clone(), self.cp);
    }
    fn open(&mut self, w: &MainWindow, path: PathBuf) {
        self.submit(w, Work::Open, absolute(path), None, None);
    }
    fn submit(
        &mut self,
        w: &MainWindow,
        kind: Work,
        file: PathBuf,
        pass: Option<String>,
        cp: Option<u32>,
    ) {
        self.search_timer.stop();
        self.reset_preview(w);
        w.set_menu_open(false);
        w.set_modal(false);
        w.set_notice("".into());
        self.cancel = Default::default();
        self.job += 1;
        let token = self.job;
        let mut e = Engine::new(self.runtime.exe.clone());
        e.password = pass.clone();
        e.codepage = cp;
        e.cancel = self.cancel.clone();
        e.progress = Arc::new(move |pct, label| {
            let _ = slint::invoke_from_event_loop(move || {
                using(|s, w| {
                    if s.job == token && !s.cancel.load(Ordering::Relaxed) {
                        w.set_progress(pct);
                        w.set_task(label.into());
                    }
                })
            });
        });
        w.set_operation(kind.label().into());
        w.set_task(file_name(&file).into());
        w.set_progress(-1);
        w.set_timing("".into());
        w.set_busy(true);
        let started = Instant::now();
        self.timer
            .start(TimerMode::Repeated, Duration::from_millis(200), move || {
                using(|_, w| {
                    let n = w.get_progress();
                    let elapsed = started.elapsed().as_secs_f32();
                    w.set_timing(
                        if n > 0 {
                            format!(
                                "{n}%      已用 {elapsed:.1} 秒      预计剩余 {:.0} 秒",
                                elapsed * (100 - n) as f32 / n as f32
                            )
                        } else {
                            format!("已用 {elapsed:.1} 秒")
                        }
                        .into(),
                    );
                })
            });
        let runtime = self.runtime.clone();
        thread::spawn(move || {
            let _guard = runtime;
            let result = kind.run(&e, &file);
            let _ = slint::invoke_from_event_loop(move || {
                using(|s, w| {
                    s.timer.stop();
                    w.set_busy(false);
                    match result {
                        Err(err) if needs_password(&err) && !matches!(kind, Work::Create(_)) => {
                            w.set_modal(true);
                            let info = file_name(&file);
                            dialogs::password(w.get_dark(), info, pass.is_some(), move |answer| {
                                let (job, path) = (kind.clone(), file.clone());
                                later(move |s, w| {
                                    w.set_modal(false);
                                    if let Some(pw) = answer {
                                        s.submit(w, job, path, Some(pw), cp);
                                    } else {
                                        s.abandon_open(&path);
                                        s.quick = None;
                                        s.queue.clear();
                                        s.exit_after = false;
                                    }
                                })
                            });
                        }
                        Err(err) => {
                            s.abandon_open(&file);
                            s.quick = None;
                            s.exit_after = false;
                            s.queue.clear();
                            if s.cancel.load(Ordering::Relaxed) {
                                s.info(w, "已取消操作");
                            } else {
                                failure(&err);
                            }
                        }
                        Ok(out) => {
                            s.secret = pass;
                            s.cp = cp;
                            s.finish(w, kind, out, started.elapsed());
                        }
                    }
                })
            });
        });
    }
    fn abandon_open(&mut self, file: &Path) {
        if self
            .exports
            .last()
            .is_some_and(|d| file.starts_with(d.path()))
            && self
                .parents
                .last()
                .is_some_and(|p| self.b.as_ref().is_some_and(|b| b.file == p.0))
        {
            self.parents.pop();
            self.exports.pop();
        }
    }
    fn virtual_path(&self, b: &Browser) -> PathBuf {
        self.parents.first().map_or_else(
            || b.file.clone(),
            |outer| outer.0.with_file_name(file_name(&b.file)),
        )
    }
    fn temporary_output(&self, dest: &Path) -> bool {
        let check = absolute(dest.to_path_buf());
        let check = check.to_string_lossy().to_lowercase();
        let path = Path::new(&check);
        self.exports
            .iter()
            .any(|d| path.starts_with(d.path().to_string_lossy().to_lowercase()))
    }
    fn finish(&mut self, w: &MainWindow, kind: Work, out: Output, elapsed: Duration) {
        match out {
            Output::Loaded(file, index) => {
                let old = self.b.take();
                let title = file_name(&file);
                w.set_archive(title.as_str().into());
                w.set_summary(
                    format!(
                        "{}    {}",
                        ext(&title).to_uppercase(),
                        bytes(file.metadata().map(|m| m.len()).unwrap_or(0))
                    )
                    .into(),
                );
                let mut b = Browser::new(file, index);
                let mut at = String::new();
                if !matches!(kind, Work::Open | Work::Create(_))
                    && let Some(prev) = old
                {
                    b.past = prev.past;
                    b.future = prev.future;
                    b.expanded = prev.expanded;
                    b.column = prev.column;
                    b.reverse = prev.reverse;
                    at = prev.at;
                }
                if !matches!(kind, Work::Open) {
                    self.info(
                        w,
                        match kind {
                            Work::Create(_) => "压缩完成",
                            Work::Refresh => "已刷新",
                            _ => "压缩包已更新",
                        },
                    );
                }
                if let Some((_, folder, _, _)) =
                    self.parents.last().filter(|(f, _, _, _)| *f == b.file)
                {
                    at = folder.clone();
                    self.parents.pop();
                }
                if !self.exports.iter().any(|d| b.file.starts_with(d.path())) {
                    self.parents.clear();
                }
                w.set_editable(b.editable() && self.parents.is_empty());
                b.nested = !self.parents.is_empty();
                b.navigate(w, at, false);
                w.set_up_enabled(w.get_up_enabled() || !self.parents.is_empty());
                self.b = Some(b);
                if let Some(k) = self.quick.take() {
                    self.action(w, &k);
                }
            }
            Output::Done => {
                if let Work::Extract(options, _) = kind {
                    if options.open_folder {
                        show_dir(&options.dest);
                    }
                    if let Some(next) = self.queue.pop_front() {
                        self.quick = Some("smart".into());
                        self.open(w, next);
                        return;
                    }
                    if self.exit_after {
                        let _ = slint::quit_event_loop();
                        return;
                    }
                    self.info(
                        w,
                        format!(
                            "解压完成  ·  {:.2} 秒    {}",
                            elapsed.as_secs_f64(),
                            options.dest.display()
                        ),
                    );
                } else {
                    self.info(
                        w,
                        format!("完整性测试通过  ·  {:.2} 秒", elapsed.as_secs_f64()),
                    );
                }
            }
            Output::Export(dir, paths, mode) => {
                let p = paths[0].clone();
                match mode {
                    SendTo::Nested => {
                        if let Some(b) = &self.b {
                            self.parents.push((
                                b.file.clone(),
                                b.at.clone(),
                                self.secret.clone(),
                                self.cp,
                            ));
                        }
                        self.exports.push(dir);
                        self.open(w, p);
                    }
                    SendTo::Viewer => {
                        self.prefs.preview = true;
                        w.set_preview(true);
                        match preview::load(&p) {
                            Ok(p) => set_preview(w, p),
                            Err(e) => failure(&e),
                        }
                    }
                    SendTo::Clipboard | SendTo::Drag => {
                        self.exports.push(dir);
                        let drag = matches!(mode, SendTo::Drag);
                        Timer::single_shot(Duration::ZERO, move || {
                            let done = if drag {
                                transfer::drag_files(&paths)
                            } else {
                                transfer::copy_files(&paths)
                            };
                            if let Err(e) = done {
                                failure(&e);
                            } else if !drag {
                                using(|s, w| s.info(w, "已复制文件，请在关闭此窗口前粘贴"));
                            }
                        });
                    }
                }
            }
        }
    }
    fn pack(&mut self, w: &MainWindow, sources: Vec<PathBuf>) {
        w.set_modal(true);
        dialogs::pack(w.get_dark(), sources, move |answer| {
            later(move |s, w| {
                w.set_modal(false);
                if let Some(opts) = answer {
                    if s.temporary_output(&opts.dest) {
                        message(
                            "保存位置",
                            "请使用“浏览”将压缩包保存到临时预览文件夹以外的位置。",
                            true,
                        );
                        return;
                    }
                    let dest = opts.dest.clone();
                    let pass = opts.password.clone();
                    s.submit(w, Work::Create(opts), dest, pass, None);
                }
            })
        });
    }
    fn extract(&mut self, w: &MainWindow, which: &str) {
        let Some(b) = self.b.as_ref() else { return };
        let logical = self.virtual_path(b);
        let dir = match which {
            "here" => logical.parent().unwrap_or(Path::new(".")).to_owned(),
            "smart" => b.index.smart(&logical),
            _ => same_name(&logical),
        };
        let names = b.names();
        if matches!(which, "folder" | "smart" | "here") {
            self.start(
                w,
                Work::Extract(
                    UnpackOptions {
                        dest: dir,
                        selected: false,
                        conflict: self.prefs.conflict.clone(),
                        open_folder: self.prefs.open_folder,
                    },
                    vec![],
                ),
            );
            return;
        }
        w.set_modal(true);
        dialogs::unpack(
            w.get_dark(),
            logical,
            dir,
            names.len(),
            which != "all" && !names.is_empty(),
            self.prefs.open_folder,
            self.prefs.conflict.clone(),
            move |result| {
                let selected = names.clone();
                later(move |s, w| {
                    w.set_modal(false);
                    if let Some(opts) = result {
                        if s.temporary_output(&opts.dest) {
                            message("解压位置", "请指定临时预览文件夹以外的位置。", true);
                            return;
                        }
                        if opts.conflict == "overwrite" && !s.parents.is_empty() {
                            message(
                                "解压嵌套压缩包",
                                "为保留外层压缩包，请选择自动重命名或跳过同名文件。",
                                true,
                            );
                            return;
                        }
                        s.prefs.open_folder = opts.open_folder;
                        s.prefs.conflict = if opts.conflict == "skip" {
                            "skip"
                        } else {
                            "rename"
                        }
                        .into();
                        s.persist(w);
                        let filter = if opts.selected { selected } else { vec![] };
                        s.start(w, Work::Extract(opts, filter));
                    }
                })
            },
        );
    }
    fn add(&mut self, w: &MainWindow, files: Vec<PathBuf>) {
        if files.is_empty() {
            return;
        }
        if self.b.is_none() {
            self.pack(w, files);
            return;
        }
        if !w.get_editable() {
            self.info(w, "当前压缩包只读");
            return;
        }
        let b = self.b.as_ref().unwrap();
        let path = if b.at.is_empty() { "/" } else { &b.at };
        if confirm(
            "向压缩包添加文件",
            &format!(
                "将 {} 个项目添加至 {} › {} ？\n同名文件将被替换。",
                files.len(),
                file_name(&b.file),
                path
            ),
        ) {
            self.start(w, Work::Add(files, b.at.clone()));
        }
    }
    fn files(&mut self, w: &MainWindow, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        if paths.len() == 1 && paths[0].is_file() && archive(&file_name(&paths[0])) {
            self.open(w, paths[0].clone());
        } else if paths.len() > 1 && paths.iter().all(|p| p.is_file() && archive(&file_name(p))) {
            if confirm(
                "批量智能解压",
                "要把每个压缩包智能解压到它所在的位置吗？选择“否”可将这些文件新建为一个压缩包。",
            ) {
                self.batch(w, paths);
            } else {
                self.pack(w, paths);
            }
        } else if w.get_editable() {
            self.add(w, paths);
        } else {
            self.pack(w, paths);
        }
    }
    fn batch(&mut self, w: &MainWindow, files: Vec<PathBuf>) {
        self.queue = files.into();
        if let Some(p) = self.queue.pop_front() {
            self.quick = Some("smart".into());
            self.open(w, p);
        }
    }
    fn persist(&self, w: &MainWindow) {
        self.prefs.apply(w);
        if let Err(err) = self.prefs.save() {
            self.info(w, format!("无法保存偏好设置：{err}"));
        }
    }
    fn action(&mut self, w: &MainWindow, k: &str) {
        if k == "cancel" {
            self.cancel.store(true, Ordering::Relaxed);
            w.set_task("正在取消，请稍候…".into());
            return;
        }
        if w.get_busy() || w.get_modal() {
            return;
        }
        if k.starts_with("menu-") {
            self.menu(w, k);
            return;
        }
        let picker = || {
            rfd::FileDialog::new()
                .add_filter("压缩文件", FORMATS)
                .add_filter("所有文件", &["*"])
        };
        match k {
            "open" => {
                if let Some(p) = picker().set_title("打开压缩包").pick_file() {
                    self.open(w, p);
                }
                return;
            }
            "batch" => {
                if let Some(files) = picker()
                    .set_title("批量智能解压到各自所在位置")
                    .pick_files()
                {
                    self.batch(w, files);
                }
                return;
            }
            "new" => {
                self.pack(w, vec![]);
                return;
            }
            "window" => {
                if let Ok(path) = std::env::current_exe() {
                    let _ = Command::new(path).spawn();
                }
                return;
            }
            "quit" => {
                let _ = slint::quit_event_loop();
                return;
            }
            "paste" => {
                let files = transfer::clipboard_files();
                if files.is_empty() {
                    self.info(w, "请先在资源管理器中复制文件");
                } else {
                    self.add(w, files);
                }
                return;
            }
            "shell" => {
                let enable = !shell::enabled();
                if confirm(
                    "资源管理器右键菜单",
                    if enable {
                        "为当前用户添加 PlumeZip 压缩与解压菜单？\nWindows 11 下请在“显示更多选项”中使用。移动或删除程序前请先取消勾选。"
                    } else {
                        "移除当前用户的 PlumeZip 右键菜单？"
                    },
                ) {
                    match shell::set_enabled(enable) {
                        Ok(()) => self.info(w, "右键菜单设置已保存"),
                        Err(e) => failure(&e),
                    }
                }
                return;
            }
            "preview" | "sidebar" | "normal" | "compact" | "system" | "light" | "dark"
            | "auto-folder" => {
                match k {
                    "preview" => self.prefs.preview = !self.prefs.preview,
                    "sidebar" => self.prefs.sidebar = !self.prefs.sidebar,
                    "compact" | "normal" => self.prefs.compact = k == "compact",
                    "auto-folder" => self.prefs.open_folder = !self.prefs.open_folder,
                    "system" => self.prefs.dark = None,
                    _ => self.prefs.dark = Some(k == "dark"),
                }
                self.persist(w);
                self.preview(w);
                return;
            }
            "help" => {
                message(
                    "PlumeZip · 键盘快捷键",
                    "打开  Ctrl+O        新建  Ctrl+N        关闭压缩包  Ctrl+W\n解压  Ctrl+E        查找  Ctrl+F        测试  Ctrl+T\n复制  Ctrl+C        粘贴  Ctrl+V        全选  Ctrl+A\n重命名  F2           刷新  F5             删除  Delete\n智能解压  Ctrl+Shift+S                  解压到此处  Ctrl+Shift+C\n上一级  Backspace      前进 / 后退  Alt + → / ←\n\n直接拖入多个压缩包可批量智能解压。\n拖出或复制文件时，临时副本保留到本窗口关闭。",
                    false,
                );
                return;
            }
            "about" => {
                message(
                    "关于 PlumeZip",
                    "PlumeZip   261231\n\nRust + Slint  ·  GPL-3.0-only\n7-Zip 26.07  © 1999–2026 Igor Pavlov\nLGPL、BSD 及 unRAR 限制，详见帮助菜单中的第三方许可。\n\nhttps://github.com/huge3286/PlumeZip\nhttps://www.7-zip.org/",
                    false,
                );
                return;
            }
            "license" => {
                if let Some(dir) = self.runtime.exe.parent()
                    && let Some(win) = std::env::var_os("WINDIR")
                {
                    let _ = Command::new(PathBuf::from(win).join("System32/notepad.exe"))
                        .arg(dir.join("License.txt"))
                        .spawn();
                }
                return;
            }
            _ => {}
        }
        let Some(b) = self.b.as_mut() else { return };
        let selected = b.names();
        match k {
            "close" => {
                self.b = None;
                self.secret = None;
                self.cp = None;
                self.parents.clear();
                self.reset_preview(w);
                w.set_items(Default::default());
                w.set_folders(Default::default());
                w.set_editable(false);
                w.set_archive("".into());
                w.set_query("".into());
                w.set_count(0);
                home(w);
            }
            "extract" | "all" | "smart" | "folder" | "here" => self.extract(w, k),
            "test" => self.start(w, Work::Test),
            "refresh" => self.start(w, Work::Refresh),
            "cp-default" | "cp-936" | "cp-65001" | "cp-932" | "cp-950" => {
                let cp = k.trim_start_matches("cp-").parse().ok();
                let path = b.file.clone();
                self.submit(w, Work::Refresh, path, self.secret.clone(), cp);
            }
            "properties" => {
                let mut data = format!(
                    "{}\n\n{} 个项目\n解压后合计 {}\n文件大小 {}",
                    b.file.display(),
                    b.index.entries.len(),
                    bytes(b.index.raw_size),
                    bytes(b.file.metadata().map(|f| f.len()).unwrap_or_default())
                );
                if let Some(e) = b.chosen() {
                    data.push_str(&format!(
                        "\n\n所选项目   {}\n算法   {}\nCRC32   {}\n已加密   {}",
                        e.path,
                        e.method,
                        e.crc,
                        if e.encrypted { "是" } else { "否" }
                    ));
                }
                message("压缩包属性", &data, false);
            }
            "reveal" => {
                if let Some(p) = b.file.parent() {
                    show_dir(p);
                }
            }
            "find" => w.invoke_find(),
            "clear" | "search" => {
                self.search_timer.stop();
                if k == "clear" {
                    w.set_query("".into());
                    w.invoke_unsearch();
                    b.refresh(w);
                    self.reset_preview(w);
                } else {
                    self.search_timer.start(
                        TimerMode::SingleShot,
                        Duration::from_millis(120),
                        || {
                            using(|s, w| {
                                if let Some(b) = &mut s.b {
                                    b.refresh(w);
                                }
                                s.reset_preview(w);
                            })
                        },
                    );
                }
            }
            "first" => {
                self.search_timer.stop();
                b.refresh(w);
                b.select(w, 0, false, false, false);
                self.preview(w);
            }
            "select-all" => {
                b.set_selected(w, (0..b.visible.len()).collect());
                self.preview(w);
            }
            "invert" => {
                b.set_selected(
                    w,
                    (0..b.visible.len())
                        .filter(|i| !b.selected.contains(i))
                        .collect(),
                );
                self.preview(w);
            }
            "none" => {
                b.set_selected(w, BTreeSet::new());
                self.preview(w);
            }
            "back" | "forward" => {
                b.history(w, k == "back");
                self.reset_preview(w);
            }
            "up" | "root" => {
                if k == "up" && !w.get_query().is_empty() {
                    self.action(w, "clear");
                } else if k == "up" && b.at.is_empty() && !self.parents.is_empty() {
                    let (path, _, pass, cp) = self.parents.last().unwrap().clone();
                    self.submit(w, Work::Open, path, pass, cp);
                } else {
                    let p = if k == "up" {
                        parent(&b.at).to_string()
                    } else {
                        String::new()
                    };
                    b.navigate(w, p, true);
                    w.set_up_enabled(w.get_up_enabled() || !self.parents.is_empty());
                    self.reset_preview(w);
                }
            }
            "activate" => {
                if let Some(e) = b.chosen() {
                    if e.dir {
                        b.navigate(w, e.path.clone(), true);
                        self.reset_preview(w);
                    } else if archive(&e.path) {
                        self.start(w, Work::Export(selected, SendTo::Nested));
                    } else if preview::supported(Path::new(&e.path)) && e.size <= 32 * 1024 * 1024 {
                        if e.encrypted {
                            self.start(w, Work::Export(selected, SendTo::Viewer));
                        } else {
                            self.prefs.preview = true;
                            w.set_preview(true);
                            self.preview(w);
                        }
                    } else {
                        self.extract(w, "extract");
                    }
                } else if !selected.is_empty() {
                    self.extract(w, "extract");
                }
            }
            "copy" | "drag" if !selected.is_empty() => self.start(
                w,
                Work::Export(
                    selected,
                    if k == "copy" {
                        SendTo::Clipboard
                    } else {
                        SendTo::Drag
                    },
                ),
            ),
            "add" if w.get_editable() => {
                if let Some(files) = rfd::FileDialog::new().set_title("添加文件").pick_files() {
                    self.add(w, files);
                }
            }
            "add-dir" if w.get_editable() => {
                if let Some(p) = rfd::FileDialog::new().set_title("添加文件夹").pick_folder() {
                    self.add(w, vec![p]);
                }
            }
            "delete" if w.get_editable() && !selected.is_empty() => {
                if confirm(
                    "删除包内项目",
                    &format!(
                        "确定从压缩包中删除选中的 {} 个项目及其内容？\n此操作无法撤销。",
                        selected.len()
                    ),
                ) {
                    self.start(w, Work::Delete(selected));
                }
            }
            "rename" if w.get_editable() && selected.len() == 1 => {
                let from = selected[0].clone();
                w.set_modal(true);
                dialogs::input(
                    w.get_dark(),
                    "重命名".into(),
                    "输入新名称".into(),
                    leaf(&from).into(),
                    move |ans| {
                        let src = from.clone();
                        later(move |s, w| {
                            w.set_modal(false);
                            if let Some(name) = ans {
                                if name.contains(['/', '\\']) || name.trim().is_empty() {
                                    s.info(w, "请输入不含路径的名称");
                                    return;
                                }
                                let new = format!(
                                    "{}{}",
                                    src.strip_suffix(leaf(&src)).unwrap_or(""),
                                    name
                                );
                                if src != new {
                                    s.start(w, Work::Rename(src, new));
                                }
                            }
                        })
                    },
                );
            }
            _ => {}
        }
    }
    fn key(&mut self, w: &MainWindow, text: &str, ctrl: bool, shift: bool, alt: bool) -> bool {
        use slint::platform::Key;
        if w.get_modal() {
            return true;
        }
        if w.get_busy() {
            if text == SharedString::from(Key::Escape).as_str() {
                self.action(w, "cancel");
            }
            return true;
        }
        let key = text.to_lowercase();
        let action = if ctrl {
            match key.as_str() {
                "o" => "open",
                "n" if shift => "window",
                "n" => "new",
                "f" => "find",
                "e" => "extract",
                "t" => "test",
                "w" => "close",
                "a" => "select-all",
                "c" if shift => "here",
                "s" if shift => "smart",
                "c" => "copy",
                "v" => "paste",
                _ => return false,
            }
        } else if alt && text == SharedString::from(Key::LeftArrow).as_str() {
            "back"
        } else if alt && text == SharedString::from(Key::RightArrow).as_str() {
            "forward"
        } else if text == SharedString::from(Key::Escape).as_str() {
            if !w.get_query().is_empty() {
                "clear"
            } else {
                "none"
            }
        } else if text == SharedString::from(Key::Return).as_str() {
            "activate"
        } else if text == SharedString::from(Key::Delete).as_str() {
            "delete"
        } else if text == SharedString::from(Key::F2).as_str() {
            "rename"
        } else if text == SharedString::from(Key::F5).as_str() {
            "refresh"
        } else if text == SharedString::from(Key::F1).as_str() {
            "help"
        } else if text == SharedString::from(Key::Backspace).as_str() {
            "up"
        } else if text == SharedString::from(Key::UpArrow).as_str()
            || text == SharedString::from(Key::DownArrow).as_str()
            || text == SharedString::from(Key::Home).as_str()
            || text == SharedString::from(Key::End).as_str()
        {
            if let Some(b) = &mut self.b
                && !b.visible.is_empty()
            {
                let i = if text == SharedString::from(Key::End).as_str() {
                    b.visible.len() - 1
                } else if b.selected.is_empty() || text == SharedString::from(Key::Home).as_str() {
                    0
                } else if text == SharedString::from(Key::DownArrow).as_str() {
                    (b.cursor + 1).min(b.visible.len() - 1)
                } else {
                    b.cursor.saturating_sub(1)
                };
                b.select(w, i, false, shift, false);
                w.invoke_jump(i as i32);
                self.preview(w);
            }
            return true;
        } else {
            return false;
        };
        self.action(w, action);
        true
    }
    fn start_args(&mut self, w: &MainWindow, args: Vec<OsString>) {
        if args.is_empty() {
            return;
        }
        let flag = args[0].to_string_lossy();
        let paths: Vec<_> = args[1..]
            .iter()
            .map(|p| absolute(PathBuf::from(p)))
            .collect();
        match flag.as_ref() {
            "--pack" => self.pack(w, paths),
            "--here" | "--folder" | "--smart" if !paths.is_empty() => {
                self.quick = Some(flag[2..].to_string());
                self.exit_after = true;
                self.open(w, paths[0].clone());
            }
            "--open" if !paths.is_empty() => self.open(w, paths[0].clone()),
            _ if args.len() == 1 && Path::new(&args[0]).is_file() => {
                self.open(w, PathBuf::from(&args[0]))
            }
            _ => self.files(w, args.into_iter().map(|s| absolute(s.into())).collect()),
        }
    }
}
fn home(w: &MainWindow) {
    w.set_status("就绪".into());
    w.set_summary("PlumeZip    261231".into());
}
fn connect(w: &MainWindow) {
    w.on_action(|key| using(|s, w| s.action(w, key.as_str())));
    w.on_select(|i, ctrl, shift, right| {
        using(|s, w| {
            if let Some(b) = s.b.as_mut() {
                b.select(w, i as usize, ctrl, shift, right);
                s.preview(w);
            }
        })
    });
    w.on_tree(|i, toggle| {
        using(|s, w| {
            if let Some(b) = s.b.as_mut()
                && let Some(target) = b.tree_paths.get(i as usize).cloned()
            {
                if toggle {
                    if !b.expanded.remove(&target) {
                        b.expanded.insert(target);
                    }
                    b.tree(w);
                } else {
                    b.navigate(w, target, true);
                    w.set_up_enabled(w.get_up_enabled() || !s.parents.is_empty());
                    s.reset_preview(w);
                }
            }
        })
    });
    w.on_sort(|column| {
        using(|s, w| {
            if let Some(b) = s.b.as_mut() {
                b.reverse = b.column == column && !b.reverse;
                b.column = column;
                b.refresh(w);
                s.reset_preview(w);
            }
        })
    });
    w.on_drag_row(|_| using(|s, w| s.action(w, "drag")));
    w.on_key(|text, ctrl, shift, alt| {
        let mut handled = false;
        using(|s, w| handled = s.key(w, text.as_str(), ctrl, shift, alt));
        handled
    });
    w.window().on_close_requested(|| {
        let mut can_close = false;
        using(|s, w| {
            if w.get_busy() {
                s.action(w, "cancel");
            } else if !w.get_modal() {
                can_close = true;
                s.preview_cancel.store(true, Ordering::Relaxed);
            }
        });
        if can_close {
            CloseRequestResponse::HideWindow
        } else {
            CloseRequestResponse::KeepWindowShown
        }
    });
    w.window().on_winit_window_event(|_, ev| {
        using(|s, w| match ev {
            WindowEvent::HoveredFile(_) => w.set_hovering(!w.get_busy() && !w.get_modal()),
            WindowEvent::HoveredFileCancelled => w.set_hovering(false),
            WindowEvent::DroppedFile(path) => {
                w.set_hovering(false);
                if !w.get_busy() && !w.get_modal() {
                    s.drops.push(path.clone());
                    s.drop_timer
                        .start(TimerMode::SingleShot, Duration::from_millis(90), || {
                            using(|s, w| {
                                let files = std::mem::take(&mut s.drops);
                                if !w.get_busy() && !w.get_modal() {
                                    s.files(w, files);
                                }
                            })
                        });
                }
            }
            WindowEvent::Focused(false) => w.set_menu_open(false),
            WindowEvent::ThemeChanged(_) if s.prefs.dark.is_none() => s.prefs.apply(w),
            _ => {}
        });
        EventResult::Propagate
    });
}
fn gui(args: Vec<OsString>) -> Result<()> {
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .select()
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let w = MainWindow::new().context("无法创建主窗口")?;
    let app = App::new(Runtime::prepare()?);
    home(&w);
    w.show()?;
    app.prefs.apply(&w);
    INSTANCE.with(|s| *s.borrow_mut() = Some((app, w.as_weak())));
    connect(&w);
    later(move |s, w| s.start_args(w, args));
    slint::run_event_loop()?;
    INSTANCE.with(|s| {
        s.borrow_mut().take();
    });
    Ok(())
}
fn main() {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    if let Some(result) = cli::dispatch(&args) {
        if result.is_err() {
            std::process::exit(1);
        }
        return;
    }
    if let Err(e) = gui(args) {
        failure(&e);
    }
}

#[cfg(test)]
mod ui_tests;
