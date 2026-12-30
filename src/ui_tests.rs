//! Exercise actual Slint layouts and models without touching the desktop.
use super::*;
use slint::platform::{Platform, WindowAdapter, software_renderer::MinimalSoftwareWindow};
use slint::{Model, PhysicalSize};
use std::rc::Rc;

struct Headless;
thread_local! { static WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const {RefCell::new(None)}; }
impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        let w = MinimalSoftwareWindow::new(Default::default());
        WINDOW.with(|active| *active.borrow_mut() = Some(w.clone()));
        Ok(w)
    }
}
fn capture(name: &str, width: u32, height: u32) {
    let canvas = WINDOW.with(|active| active.borrow().as_ref().unwrap().clone());
    canvas.set_size(PhysicalSize::new(width, height));
    slint::platform::update_timers_and_animations();
    let frame = canvas.take_snapshot().unwrap();
    assert_eq!(frame.width(), width);
    if let Some(path) = std::env::var_os("PLUME_CAPTURE") {
        let folder = PathBuf::from(path);
        fs::create_dir_all(&folder).unwrap();
        image::save_buffer(
            folder.join(format!("{name}.png")),
            frame.as_bytes(),
            frame.width(),
            frame.height(),
            image::ColorType::Rgba8,
        )
        .unwrap();
    }
}
fn click(w: &slint::Window, x: f32, y: f32) {
    use slint::platform::{PointerEventButton, WindowEvent};
    let p = slint::LogicalPosition::new(x, y);
    w.dispatch_event(WindowEvent::PointerMoved { position: p });
    w.dispatch_event(WindowEvent::PointerPressed {
        position: p,
        button: PointerEventButton::Left,
    });
    w.dispatch_event(WindowEvent::PointerReleased {
        position: p,
        button: PointerEventButton::Left,
    });
    slint::platform::update_timers_and_animations();
}

#[test]
fn main_window_browse_select_filter_and_theme() -> Result<()> {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let w = MainWindow::new()?;
    w.show()?;
    home(&w);
    let mut app = App::new(Runtime::prepare()?);
    app.prefs = Prefs::default();
    app.prefs.dark = Some(false);
    app.prefs.apply(&w);
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("source");
    fs::create_dir(&dir)?;
    for folder in ["assets", "src", "ui", "scripts", "docs"] {
        fs::create_dir(dir.join(folder))?;
    }
    for folder in ["assets", "src", "ui", "scripts"] {
        for file in fs::read_dir(folder)? {
            let file = file?;
            if file.file_type()?.is_file() {
                fs::copy(file.path(), dir.join(folder).join(file.file_name()))?;
            }
        }
    }
    for file in [
        "build.rs",
        "LICENSE",
        "Cargo.toml",
        "Cargo.lock",
        ".gitignore",
    ] {
        fs::copy(file, dir.join(file))?;
    }
    fs::copy(
        concat!(env!("OUT_DIR"), "/PlumeZip.ico"),
        dir.join("PlumeZip.ico"),
    )?;
    let archive = temp.path().join("PlumeZip-261231.zip");
    let e = Engine::new(app.runtime.exe.clone());
    e.create(
        &fs::read_dir(&dir)?
            .map(|p| p.unwrap().path())
            .collect::<Vec<_>>(),
        &archive,
        "zip",
        5,
        0,
        false,
    )?;
    let output = Work::Open.run(&e, &archive)?;
    capture("home", 1160, 720);
    app.finish(&w, Work::Open, output, Duration::ZERO);
    INSTANCE.with(|s| *s.borrow_mut() = Some((app, w.as_weak())));
    connect(&w);
    assert!(w.get_editable());
    let i = w
        .get_items()
        .iter()
        .position(|x| x.name == "PlumeZip.ico")
        .unwrap();
    w.invoke_select(i as i32, false, false, false);
    assert_eq!(w.get_count(), 1);
    set_preview(&w, preview::load(&dir.join("PlumeZip.ico"))?);
    capture("main", 1190, 688);
    w.set_dark(true);
    capture("dark", 1190, 688);
    w.set_dark(false);
    capture("narrow", 890, 530);
    click(w.window(), 34., 15.);
    assert!(w.get_menu_open());
    capture("menu", 1000, 670);
    w.set_menu_open(false);
    w.invoke_select(1, true, false, false);
    assert_eq!(w.get_count(), 2);
    w.invoke_action("select-all".into());
    assert_eq!(w.get_count() as usize, w.get_items().row_count());
    w.invoke_select(0, false, false, false);
    w.invoke_action("activate".into());
    assert_eq!(w.get_location().as_str(), "assets");
    w.invoke_action("up".into());
    assert_eq!(w.get_location().as_str(), "");
    w.set_query("main.rs".into());
    w.invoke_action("first".into());
    assert_eq!(w.get_count(), 1);
    assert_eq!(w.get_focus_row().name, "main.rs");
    w.invoke_action("clear".into());
    w.invoke_action("close".into());
    assert_eq!(w.get_archive(), "");
    assert!(!w.get_editable());
    w.hide()?;
    INSTANCE.with(|s| {
        s.borrow_mut().take();
    });
    Ok(())
}
