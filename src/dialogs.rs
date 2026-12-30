//! Non-blocking Slint dialogs. Each operation resolves exactly once, including
//! cancellation via the title bar, Escape and window creation failures.
use crate::{InputWindow, PackWindow, UnpackWindow};
use slint::{
    CloseRequestResponse, ComponentHandle, Model, ModelRc, SharedString, VecModel,
    winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent},
};
use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    path::{Path, PathBuf},
    rc::Rc,
};

#[derive(Clone)]
pub struct PackOptions {
    pub sources: Vec<PathBuf>,
    pub dest: PathBuf,
    pub format: String,
    pub level: u8,
    pub password: Option<String>,
    pub split_mb: u32,
    pub encrypt_names: bool,
}

#[derive(Clone)]
pub struct UnpackOptions {
    pub dest: PathBuf,
    pub selected: bool,
    pub open_folder: bool,
    pub conflict: String,
}

const FORMATS: [&str; 6] = ["zip", "7z", "tar", "tar.gz", "tar.bz2", "tar.xz"];
const LEVELS: [u8; 6] = [0, 1, 3, 5, 7, 9];
const CONFLICTS: [&str; 3] = ["rename", "skip", "overwrite"];

fn string(path: &Path) -> SharedString {
    path.to_string_lossy().as_ref().into()
}

fn picker(ui: &impl ComponentHandle) -> rfd::FileDialog {
    ui.window()
        .with_winit_window(|w| rfd::FileDialog::new().set_parent(w))
        .unwrap_or_default()
}

fn show(ui: &impl ComponentHandle, dark: bool, failed: impl FnOnce()) {
    #[cfg(windows)]
    let parent = unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId,
        };
        // Snapshot the current owner before show() activates the new window.
        let hwnd = GetForegroundWindow();
        let mut rect = windows_sys::Win32::Foundation::RECT::default();
        let mut pid = 0;
        (!hwnd.is_null()
            && GetWindowThreadProcessId(hwnd, &mut pid) != 0
            && pid == std::process::id()
            && GetWindowRect(hwnd, &mut rect) != 0)
            .then_some((hwnd, rect))
    };
    if ui.show().is_err() {
        failed();
        return;
    }
    ui.window().with_winit_window(|w| {
        use slint::winit_030::winit::window::Theme;
        w.set_theme(Some(if dark { Theme::Dark } else { Theme::Light }));
    });
    #[cfg(windows)]
    if let Some((owner, r)) = parent {
        ui.window().with_winit_window(|w| {
            use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
            use windows_sys::Win32::UI::WindowsAndMessaging::{GWLP_HWNDPARENT, SetWindowLongPtrW};
            if let Ok(handle) = w.window_handle()
                && let RawWindowHandle::Win32(win) = handle.as_raw()
                && win.hwnd.get() != owner as isize
            {
                // Keep the dialog above its owner without making it topmost system-wide.
                unsafe {
                    SetWindowLongPtrW(win.hwnd.get() as _, GWLP_HWNDPARENT, owner as isize);
                }
            }
            let size = w.outer_size();
            let mut x = (r.left + r.right - size.width as i32) / 2;
            let mut y = (r.top + r.bottom - size.height as i32) / 2;
            if let Some(monitor) = w.available_monitors().find(|mon| {
                let p = mon.position();
                let s = mon.size();
                let (cx, cy) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
                (p.x..p.x + s.width as i32).contains(&cx)
                    && (p.y..p.y + s.height as i32).contains(&cy)
            }) {
                let p = monitor.position();
                let screen = monitor.size();
                x = x.clamp(p.x, p.x + screen.width.saturating_sub(size.width) as i32);
                y = y.clamp(
                    p.y,
                    p.y + screen.height.saturating_sub(size.height + 44) as i32,
                );
            }
            w.set_outer_position(slint::winit_030::winit::dpi::PhysicalPosition::new(x, y));
        });
    }
}

fn completion<T: 'static>(
    ui: &(impl ComponentHandle + 'static),
    done: impl Fn(Option<T>) + 'static,
) -> Rc<dyn Fn(Option<T>)> {
    let weak = ui.as_weak();
    let finished = Cell::new(false);
    let resolve: Rc<dyn Fn(Option<T>)> = Rc::new(move |result| {
        if finished.replace(true) {
            return;
        }
        if let Some(ui) = weak.upgrade() {
            let _ = ui.hide();
        }
        done(result);
    });
    let close = resolve.clone();
    ui.window().on_close_requested(move || {
        close(None);
        CloseRequestResponse::KeepWindowShown
    });
    resolve
}

fn creation_error<T>(err: slint::PlatformError, done: impl Fn(Option<T>)) {
    rfd::MessageDialog::new()
        .set_title("PlumeZip")
        .set_description(format!("无法打开对话框\n{err}"))
        .set_level(rfd::MessageLevel::Error)
        .show();
    done(None);
}

fn format_of(ui: &PackWindow) -> &'static str {
    FORMATS[ui.get_format_id().clamp(0, FORMATS.len() as i32 - 1) as usize]
}

fn suggested_path(paths: &[PathBuf], format: &str) -> Option<PathBuf> {
    let first = paths.first()?;
    let dir = first.parent()?;
    let stem = if paths.len() > 1 {
        dir.file_name()
    } else if first.is_dir() {
        first.file_name()
    } else {
        first.file_stem()
    };
    let stem = stem.unwrap_or("新建压缩包".as_ref()).to_string_lossy();
    let mut proposed = dir.join(format!("{stem}.{format}"));
    for i in 2..=9999 {
        if !proposed.exists() {
            break;
        }
        proposed = dir.join(format!("{stem} ({i}).{format}"));
    }
    Some(proposed)
}

fn with_format(value: &str, format: &str) -> String {
    let old = value.to_ascii_lowercase();
    for suffix in FORMATS {
        if old.ends_with(&format!(".{suffix}")) {
            let base = &value[..value.len() - suffix.len() - 1];
            return format!("{base}.{format}");
        }
    }
    format!("{value}.{format}")
}

fn checked_path(value: &str) -> Result<PathBuf, &'static str> {
    let path = PathBuf::from(value.trim().trim_matches('"'));
    if !path.is_absolute() {
        return Err("请填写完整路径，或点击“浏览”选择位置");
    }
    if path.components().any(|c| {
        matches!(c, std::path::Component::Normal(s) if
            s.to_string_lossy().contains(['<','>',':','"','|','?','*','\n','\r'])
            || s.to_string_lossy().ends_with(['.', ' ']))
    }) {
        return Err("路径中含有 Windows 不允许的字符");
    }
    Ok(path)
}

#[derive(Default)]
struct Sources {
    paths: Vec<PathBuf>,
    checks: Rc<VecModel<bool>>,
    suggestion: SharedString,
}

impl Sources {
    fn suggest(&mut self, ui: &PackWindow) {
        if ui.get_dest().is_empty() || ui.get_dest() == self.suggestion {
            self.suggestion = suggested_path(&self.paths, format_of(ui))
                .as_deref()
                .map(string)
                .unwrap_or_default();
            ui.set_dest(self.suggestion.clone());
        }
    }

    fn refresh(&mut self, ui: &PackWindow, added: Vec<PathBuf>) {
        let mut seen = self.paths.iter().cloned().collect::<HashSet<_>>();
        self.paths
            .extend(added.into_iter().filter(|path| seen.insert(path.clone())));
        let mut names = Vec::with_capacity(self.paths.len());
        let mut folders = Vec::with_capacity(self.paths.len());
        for p in &self.paths {
            names.push(string(p.file_name().map(Path::new).unwrap_or(p)));
            folders.push(string(p.parent().unwrap_or(Path::new(""))));
        }
        self.checks = Rc::new(VecModel::from(vec![false; self.paths.len()]));
        ui.set_folders(ModelRc::new(VecModel::from(folders)));
        ui.set_marked(self.checks.clone().into());
        ui.set_marked_count(0);
        ui.set_names(ModelRc::new(VecModel::from(names)));
        ui.set_error("".into());
        self.suggest(ui);
    }

    fn toggle(&self, ui: &PackWindow, index: i32) {
        if index < 0 {
            let mark = ui.get_marked_count() as usize != self.paths.len();
            self.checks.set_vec(vec![mark; self.paths.len()]);
            ui.set_marked_count(if mark { self.paths.len() as i32 } else { 0 });
        } else if let Some(checked) = self.checks.row_data(index as usize) {
            self.checks.set_row_data(index as usize, !checked);
            ui.set_marked_count(ui.get_marked_count() + if checked { -1 } else { 1 });
        }
    }

    fn remove(&mut self, ui: &PackWindow) {
        let mut index = 0;
        self.paths.retain(|_| {
            let checked = self.checks.row_data(index).unwrap_or(false);
            index += 1;
            !checked
        });
        self.refresh(ui, vec![]);
    }
}

fn options(ui: &PackWindow, sources: &[PathBuf]) -> Result<PackOptions, &'static str> {
    if sources.is_empty() {
        return Err("请先添加要压缩的文件或文件夹");
    }
    let format = format_of(ui);
    let mut dest = checked_path(&ui.get_dest())?;
    if dest.is_dir() || dest.file_name().is_none() {
        return Err("请在保存路径中填写压缩包名称");
    }
    if !dest
        .to_string_lossy()
        .to_ascii_lowercase()
        .ends_with(&format!(".{format}"))
    {
        dest = PathBuf::from(with_format(&dest.to_string_lossy(), format));
        ui.set_dest(string(&dest));
    }
    if dest.exists() {
        return Err("压缩包已存在，请使用其他文件名");
    }
    if sources.iter().any(|p| dest.starts_with(p)) {
        return Err("请将压缩包保存到所选文件夹之外");
    }
    let key = ui.get_password();
    if key != ui.get_repeated() {
        return Err("两次输入的密码不一致");
    }
    if key.contains(['\r', '\n', '\0']) || key.len() > 1024 {
        return Err("密码不能超过 1024 字节或含有换行和空字符");
    }
    if format == "zip" && !key.bytes().all(|b| (32..=126).contains(&b)) {
        return Err("ZIP 密码仅支持可打印的 ASCII 字符，中文密码请选择 7Z");
    }
    let volume = ui.get_split_mb();
    let split_mb = if volume.trim().is_empty() {
        0
    } else {
        volume
            .trim()
            .parse::<u32>()
            .map_err(|_| "分卷大小应为整数，单位为 MB")?
    };
    if !matches!(format, "zip" | "7z") && (split_mb != 0 || !key.is_empty()) {
        return Err("当前格式不支持加密和分卷，请切回 ZIP 或 7Z 取消设置");
    }
    if format.starts_with("tar.") && ui.get_level_id() == 0 {
        return Err("仅存储请选择 TAR，当前格式请使用其他压缩级别");
    }
    if split_mb > 0 && PathBuf::from(format!("{}.001", dest.display())).exists() {
        return Err("首个分卷已存在，请使用其他文件名");
    }
    Ok(PackOptions {
        sources: sources.to_vec(),
        dest,
        format: format.to_owned(),
        level: LEVELS[ui.get_level_id().clamp(0, LEVELS.len() as i32 - 1) as usize],
        password: (!key.is_empty()).then(|| key.to_string()),
        split_mb,
        encrypt_names: ui.get_hide_names() && format == "7z" && !key.is_empty(),
    })
}

pub fn pack(dark: bool, initial: Vec<PathBuf>, done: impl Fn(Option<PackOptions>) + 'static) {
    let ui = match PackWindow::new() {
        Ok(ui) => ui,
        Err(err) => return creation_error(err, done),
    };
    ui.set_dark(dark);
    let finish = completion(&ui, done);
    let cancel = finish.clone();
    ui.on_dismiss(move || cancel(None));

    let state = Rc::new(RefCell::new(Sources::default()));
    state.borrow_mut().refresh(&ui, initial);
    let weak = ui.as_weak();
    let inputs = state.clone();
    ui.on_mark(move |index| {
        if let Some(ui) = weak.upgrade() {
            inputs.borrow().toggle(&ui, index);
        }
    });
    let weak = ui.as_weak();
    let inputs = state.clone();
    ui.on_remove_files(move || {
        if let Some(ui) = weak.upgrade() {
            inputs.borrow_mut().remove(&ui);
        }
    });
    let weak = ui.as_weak();
    let inputs = state.clone();
    ui.on_add_files(move || {
        if let Some(ui) = weak.upgrade()
            && let Some(files) = picker(&ui).set_title("添加文件").pick_files()
        {
            inputs.borrow_mut().refresh(&ui, files);
        }
    });
    let weak = ui.as_weak();
    let inputs = state.clone();
    ui.on_add_folder(move || {
        if let Some(ui) = weak.upgrade()
            && let Some(paths) = picker(&ui).set_title("添加文件夹").pick_folders()
        {
            inputs.borrow_mut().refresh(&ui, paths);
        }
    });
    let weak = ui.as_weak();
    let inputs = state.clone();
    let pending = Rc::new(RefCell::new(Vec::new()));
    let timer = slint::Timer::default();
    ui.window().on_winit_window_event(move |_, event| {
        let Some(ui) = weak.upgrade() else {
            return EventResult::Propagate;
        };
        match event {
            WindowEvent::HoveredFile(_) => ui.set_hovering(true),
            WindowEvent::HoveredFileCancelled => ui.set_hovering(false),
            WindowEvent::DroppedFile(path) => {
                ui.set_hovering(false);
                pending.borrow_mut().push(path.clone());
                // Winit emits one event per path. Rebuild the model once for the batch.
                let batch = pending.clone();
                let inputs = inputs.clone();
                let ui = ui.as_weak();
                timer.start(
                    slint::TimerMode::SingleShot,
                    std::time::Duration::from_millis(30),
                    move || {
                        if let Some(ui) = ui.upgrade() {
                            inputs.borrow_mut().refresh(&ui, batch.take());
                        }
                    },
                );
            }
            _ => {}
        }
        EventResult::Propagate
    });

    let weak = ui.as_weak();
    let inputs = state.clone();
    ui.on_change_format(move |_| {
        let Some(ui) = weak.upgrade() else { return };
        if format_of(&ui) != "7z" {
            ui.set_hide_names(false);
        }
        if format_of(&ui).starts_with("tar.") && ui.get_level_id() == 0 {
            ui.set_level_id(1);
        }
        let dest = ui.get_dest();
        let mut inputs = inputs.borrow_mut();
        if dest.is_empty() || dest == inputs.suggestion {
            inputs.suggest(&ui);
        } else {
            ui.set_dest(with_format(&dest, format_of(&ui)).into());
        }
        ui.set_error("".into());
    });
    let weak = ui.as_weak();
    ui.on_browse(move || {
        let Some(ui) = weak.upgrade() else { return };
        let dest = PathBuf::from(ui.get_dest().as_str());
        let format = format_of(&ui);
        let mut chooser = picker(&ui)
            .set_title("保存压缩包")
            .add_filter(format.to_ascii_uppercase(), &[format]);
        if let Some(parent) = dest.parent() {
            chooser = chooser.set_directory(parent);
        }
        if let Some(name) = dest.file_name() {
            chooser = chooser.set_file_name(name.to_string_lossy());
        }
        if let Some(path) = chooser.save_file() {
            ui.set_dest(with_format(&path.to_string_lossy(), format).into());
            ui.set_error("".into());
        }
    });
    let weak = ui.as_weak();
    let accept = finish.clone();
    ui.on_submit(move || {
        let Some(ui) = weak.upgrade() else { return };
        let result = options(&ui, &state.borrow().paths);
        match result {
            Ok(opts) => accept(Some(opts)),
            Err(err) => ui.set_error(err.into()),
        }
    });
    show(&ui, dark, || finish(None));
}

fn archive_base(name: &str) -> &str {
    let lower = name.to_ascii_lowercase();
    for suffix in [
        ".tar.gz",
        ".tar.xz",
        ".tar.bz2",
        ".tar.zst",
        ".7z.001",
        ".zip.001",
        ".part1.rar",
        ".part01.rar",
    ] {
        if lower.ends_with(suffix) && name.len() > suffix.len() {
            return &name[..name.len() - suffix.len()];
        }
    }
    Path::new(name)
        .file_stem()
        .and_then(|v| v.to_str())
        .unwrap_or(name)
}

#[allow(clippy::too_many_arguments)]
pub fn unpack(
    dark: bool,
    archive: PathBuf,
    default_dest: PathBuf,
    count: usize,
    selected: bool,
    open_folder: bool,
    conflict: String,
    done: impl Fn(Option<UnpackOptions>) + 'static,
) {
    let ui = match UnpackWindow::new() {
        Ok(ui) => ui,
        Err(err) => return creation_error(err, done),
    };
    let name = archive.file_name().unwrap_or_default().to_string_lossy();
    let parent = archive.parent().unwrap_or(Path::new(".")).to_owned();
    let named = parent.join(archive_base(&name));
    ui.set_dark(dark);
    ui.set_archive_name(name.as_ref().into());
    ui.set_count(count as i32);
    ui.set_scope_id(i32::from(count > 0 && selected));
    ui.set_conflict_id(CONFLICTS.iter().position(|c| *c == conflict).unwrap_or(0) as i32);
    ui.set_open_folder(open_folder);
    ui.set_dest(string(&default_dest));
    let finish = completion(&ui, done);
    let cancel = finish.clone();
    ui.on_dismiss(move || cancel(None));
    let weak = ui.as_weak();
    ui.on_quick_path(move |which| {
        if let Some(ui) = weak.upgrade() {
            ui.set_dest(string(match which {
                0 => &parent,
                1 => &named,
                _ => &default_dest,
            }));
            ui.set_error("".into());
        }
    });
    let weak = ui.as_weak();
    ui.on_browse(move || {
        let Some(ui) = weak.upgrade() else { return };
        let current = PathBuf::from(ui.get_dest().as_str());
        let mut chooser = picker(&ui).set_title("选择解压位置");
        if let Some(path) = current.ancestors().find(|p| p.is_dir()) {
            chooser = chooser.set_directory(path);
        }
        if let Some(path) = chooser.pick_folder() {
            ui.set_dest(string(&path));
            ui.set_error("".into());
        }
    });
    let weak = ui.as_weak();
    let accept = finish.clone();
    ui.on_submit(move || {
        let Some(ui) = weak.upgrade() else { return };
        let dest = match checked_path(&ui.get_dest()) {
            Ok(path) if !path.is_file() => path,
            Ok(_) => return ui.set_error("指定位置是一个文件，请选择文件夹".into()),
            Err(err) => return ui.set_error(err.into()),
        };
        accept(Some(UnpackOptions {
            dest,
            selected: count > 0 && ui.get_scope_id() == 1,
            open_folder: ui.get_open_folder(),
            conflict: CONFLICTS[ui.get_conflict_id().clamp(0, 2) as usize].to_owned(),
        }));
    });
    show(&ui, dark, || finish(None));
}

pub fn password(dark: bool, file: String, retry: bool, done: impl Fn(Option<String>) + 'static) {
    let file = Path::new(&file)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    prompt(
        dark,
        "输入密码".into(),
        format!("请输入“{file}”的密码"),
        None,
        retry,
        done,
    );
}

pub fn input(
    dark: bool,
    title: String,
    label: String,
    initial: String,
    done: impl Fn(Option<String>) + 'static,
) {
    prompt(dark, title, label, Some(initial), false, done);
}

fn prompt(
    dark: bool,
    title: String,
    label: String,
    initial: Option<String>,
    retry: bool,
    done: impl Fn(Option<String>) + 'static,
) {
    let ui = match InputWindow::new() {
        Ok(ui) => ui,
        Err(err) => return creation_error(err, done),
    };
    ui.set_dark(dark);
    ui.set_heading(title.into());
    ui.set_label(label.into());
    ui.set_secret(initial.is_none());
    if retry {
        ui.set_error("密码不正确，请重试".into());
    }
    if let Some(value) = &initial {
        ui.set_value(value.as_str().into());
    }
    let finish = completion(&ui, done);
    let cancel = finish.clone();
    ui.on_dismiss(move || cancel(None));
    let weak = ui.as_weak();
    let accept = finish.clone();
    ui.on_submit(move || {
        let Some(ui) = weak.upgrade() else { return };
        let value = ui.get_value();
        if ui.get_secret() && value.len() > 1024 {
            ui.set_error("密码不能超过 1024 字节".into());
        } else if value.is_empty() || value.contains(['\0', '\r', '\n']) {
            ui.set_error("请输入有效内容".into());
        } else {
            accept(Some(value.to_string()));
        }
    });
    show(&ui, dark, || finish(None));
    if let Some(value) = initial {
        let end = value.rfind('.').filter(|&i| i != 0).unwrap_or(value.len());
        ui.invoke_select_name(end as i32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_changes_preserve_unicode_and_compound_names() {
        assert_eq!(with_format("导出.TAR.BZ2", "7z"), "导出.7z");
        assert_eq!(with_format("notes.v2", "zip"), "notes.v2.zip");
        assert_eq!(archive_base("旅途.7z.001"), "旅途");
        assert_eq!(archive_base("a.b.tar.XZ"), "a.b");
        assert_eq!(archive_base("a.part01.rar"), "a");
    }
}
