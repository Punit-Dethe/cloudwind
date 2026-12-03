//! Windows shelf feasibility spike. Run with `--help` for the measurement options.

#[cfg(not(windows))]
fn main() {
    eprintln!("The shelf spike runs on Windows.");
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    spike::run()
}

#[cfg(windows)]
mod spike {
    use std::{
        cell::Cell,
        env, mem, ptr,
        rc::Rc,
        sync::Arc,
        time::{Duration, Instant},
    };

    use anyhow::{anyhow, bail, ensure, Context, Result};
    use cloudwind_platform::{
        apply_shelf_window_style, foreground_app, place_top_center, register_global_hotkey,
        Backdrop, MonitorChoice, Rect, ShelfWindowHandle, Size, StyleOpts,
    };
    use cloudwind_shelf_core::DEFAULT_HOTKEY;
    use slint::{
        winit_030::{winit::platform::windows::WindowAttributesExtWindows, WinitWindowAccessor},
        ComponentHandle, Model, Timer, TimerMode,
    };
    use tray_icon::{
        menu::{ContextMenu, Menu, MenuEvent, MenuItem},
        Icon, TrayIconBuilder,
    };
    use windows_sys::Win32::{
        Foundation::{HWND, POINT, RECT},
        Graphics::{
            Dwm::{
                DwmGetWindowAttribute, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_WINDOW_CORNER_PREFERENCE,
            },
            Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST},
        },
        System::{
            ProcessStatus::{
                EmptyWorkingSet, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
                PROCESS_MEMORY_COUNTERS_EX2,
            },
            Threading::{GetCurrentProcess, GetCurrentThreadId},
        },
        UI::{
            HiDpi::{
                GetAwarenessFromDpiAwarenessContext, GetDpiForWindow, GetThreadDpiAwarenessContext,
                SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
                DPI_AWARENESS_PER_MONITOR_AWARE,
            },
            Input::KeyboardAndMouse::{
                GetAsyncKeyState, SendInput, INPUT, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
                KEYEVENTF_KEYUP, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
                MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT, VK_CONTROL, VK_ESCAPE,
                VK_SHIFT,
            },
            WindowsAndMessaging::{
                GetCursorPos, GetForegroundWindow, GetMenuItemID, GetSystemMetrics,
                GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
                PostMessageW, SendMessageW, SetCursorPos, SetWindowPos, WindowFromPoint,
                GWL_EXSTYLE, MA_NOACTIVATE, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
                SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE,
                SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, WM_COMMAND, WM_MOUSEACTIVATE,
                WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
            },
        },
    };

    const SIZE: Size = Size {
        width: 760,
        height: 224,
    };
    const ANIMATION: Duration = Duration::from_millis(180);
    const HELP: &str = "spike [--renderer software|femtovg|skia] [--backdrop acrylic|mica|blur|none] [--measure] [--verify]\n+        --measure samples memory before creation, hidden, visible with 50 cards, and trimmed\n+        --verify uses the desktop cursor, clicks the shelf, and sends its global hotkey";

    slint::slint! {
        #[edition = "1.19"]
        import { ScrollView } from "std-widgets.slint";

        export component SpikeWindow inherits Window {
            in property <[string]> cards;
            in property <bool> revealed;
            out property <bool> first-card-hovered;
            out property <int> clicks;
            callback toggle();
            title: "Cloudwind Shelf Spike";
            preferred-width: 760px;
            preferred-height: 224px;
            no-frame: true;
            always-on-top: true;
            background: transparent;

            Rectangle {
                y: root.revealed ? 0px : -24px;
                width: parent.width;
                height: parent.height;
                opacity: root.revealed ? 1 : 0;
                animate y, opacity { duration: 160ms; easing: ease-out; }
                background: #171a23cf;
                border-radius: 20px;
                border-width: 1px;
                border-color: #a4adce32;
                clip: true;

                Rectangle {
                    x: 16px;
                    y: 15px;
                    width: parent.width - 32px;
                    height: 35px;
                    border-radius: 10px;
                    background: #06081099;
                    Text {
                        x: 12px;
                        text: "Search shelf";
                        color: #b6bccf;
                        font-size: 14px;
                        vertical-alignment: center;
                    }
                }

                HorizontalLayout {
                    x: 16px;
                    y: 59px;
                    height: 28px;
                    spacing: 7px;
                    for label[i] in ["History", "Prompts", "Colors", "Assets", "Inspirations"]: Rectangle {
                        width: chip.preferred-width + 24px;
                        border-radius: 14px;
                        background: i == 0 ? #f1f3fa : #2e3347;
                        chip := Text {
                            text: label;
                            color: i == 0 ? #202439 : #e0e2ef;
                            font-size: 12px;
                            horizontal-alignment: center;
                            vertical-alignment: center;
                        }
                    }
                }

                ScrollView {
                    x: 16px;
                    y: 97px;
                    width: parent.width - 32px;
                    height: 111px;
                    content-width: max(self.width, root.cards.length * 144px - 10px);
                    content-height: 100px;
                    horizontal-scrollbar-policy: as-needed;
                    vertical-scrollbar-policy: always-off;
                    for label[i] in root.cards: Rectangle {
                        x: i * 144px;
                        width: 134px;
                        height: 97px;
                        border-radius: 13px;
                        background: pointer.has-hover ? #4a506b : [
                            #343b4e, #384461, #39354c, #44405a, #31394d
                        ][mod(i, 5)];
                        Text {
                            x: 11px;
                            y: 12px;
                            text: label;
                            color: #f5f5fc;
                            font-size: 13px;
                        }
                        Text {
                            x: 11px;
                            y: 66px;
                            text: ["Link", "Image", "Text", "Color", "Video"][mod(i, 5)];
                            color: #c5c9dc;
                            font-size: 11px;
                        }
                        pointer := TouchArea {
                            changed has-hover => {
                                if i == 0 { root.first-card-hovered = self.has-hover; }
                            }
                            clicked => { root.clicks += 1; }
                        }
                    }
                }
            }
        }
    }

    struct Options {
        renderer: String,
        backdrop: Backdrop,
        measure: bool,
        verify: bool,
    }

    impl Options {
        fn parse() -> Result<Option<Self>> {
            let mut opts = Self {
                renderer: "software".into(),
                backdrop: Backdrop::Blur,
                measure: false,
                verify: false,
            };
            let mut args = env::args().skip(1);
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "--renderer" => {
                        opts.renderer = args.next().context("--renderer requires a name")?;
                        match opts.renderer.as_str() {
                            "software" | "femtovg" => {}
                            "skia" if cfg!(feature = "renderer-skia") => {}
                            "skia" => bail!("Rebuild with --features renderer-skia"),
                            name => bail!("Unknown renderer {name}"),
                        }
                    }
                    "--backdrop" => {
                        opts.backdrop = match args.next().as_deref() {
                            Some("acrylic") => Backdrop::Acrylic,
                            Some("mica") => Backdrop::Mica,
                            Some("blur") => Backdrop::Blur,
                            Some("none") => Backdrop::None,
                            _ => bail!("Choose --backdrop acrylic|mica|blur|none"),
                        };
                    }
                    "--measure" => opts.measure = true,
                    "--verify" => opts.verify = true,
                    "-h" | "--help" => {
                        println!("{HELP}");
                        return Ok(None);
                    }
                    _ => bail!("Unknown option {arg}\n{HELP}"),
                }
            }
            Ok(Some(opts))
        }
    }

    pub(super) fn run() -> Result<()> {
        let Some(opts) = Options::parse()? else {
            return Ok(());
        };
        // The tray creates an HWND before winit starts. Set DPI awareness before either one.
        unsafe {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            ensure!(
                GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext())
                    == DPI_AWARENESS_PER_MONITOR_AWARE,
                "could not enable per-monitor DPI awareness"
            );
        }
        let menu = Menu::new();
        let toggle = MenuItem::new("Toggle shelf", true, None);
        let quit = MenuItem::new("Quit spike", true, None);
        menu.append(&toggle)?;
        menu.append(&quit)?;
        let command = unsafe { GetMenuItemID(menu.hpopupmenu() as _, 0) };
        ensure!(
            command != u32::MAX,
            "could not obtain the tray menu command ID"
        );
        let icon = Icon::from_rgba([102, 135, 241, 255].repeat(16 * 16), 16, 16)?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("Cloudwind Shelf Spike")
            .with_icon(icon)
            .build()?;

        println!("renderer={} backdrop={:?}", opts.renderer, opts.backdrop);
        if opts.measure {
            print_memory("before_window")?;
        }
        slint::BackendSelector::new()
            .backend_name("winit".into())
            .renderer_name(opts.renderer.clone())
            .with_winit_window_attributes_hook(|attrs| {
                attrs
                    .with_visible(false)
                    .with_active(false)
                    .with_skip_taskbar(true)
            })
            .select()?;

        let shelf = Rc::new(Shelf {
            ui: SpikeWindow::new()?,
            handle: Cell::new(None),
            shown: Cell::new(false),
            started: Cell::new(false),
            hide_timer: Timer::default(),
            escape_timer: Timer::default(),
            error: Cell::new(None),
            opts,
        });
        let weak = Rc::downgrade(&shelf);
        shelf.ui.on_toggle(move || {
            if let Some(shelf) = weak.upgrade() {
                if let Err(error) = shelf.toggle() {
                    shelf.fail(error);
                }
            }
        });
        let from_hotkey = shelf.ui.as_weak();
        let _hotkey = register_global_hotkey(
            DEFAULT_HOTKEY,
            Box::new(move || {
                let _ = from_hotkey.upgrade_in_event_loop(|ui| ui.invoke_toggle());
            }),
        )?;
        let from_tray = shelf.ui.as_weak();
        let (toggle_id, quit_id) = (toggle.id().clone(), quit.id().clone());
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            if event.id == toggle_id {
                let _ = from_tray.upgrade_in_event_loop(|ui| ui.invoke_toggle());
            } else if event.id == quit_id {
                let _ = slint::quit_event_loop();
            }
        })));

        let starting = shelf.clone();
        let tray_hwnd = tray.window_handle();
        shelf.ui.window().on_close_requested(|| {
            let _ = slint::quit_event_loop();
            slint::CloseRequestResponse::KeepWindowShown
        });
        slint::spawn_local(async move {
            if let Err(error) = starting.start(tray_hwnd, command).await {
                starting.fail(error);
            }
        })?;
        slint::run_event_loop_until_quit()?;
        shelf.error.take().map_or(Ok(()), Err)
    }

    struct Shelf {
        ui: SpikeWindow,
        handle: Cell<Option<ShelfWindowHandle>>,
        shown: Cell<bool>,
        started: Cell<bool>,
        hide_timer: Timer,
        escape_timer: Timer,
        error: Cell<Option<anyhow::Error>>,
        opts: Options,
    }

    impl Shelf {
        async fn start(self: &Rc<Self>, tray: HWND, command: u32) -> Result<()> {
            let winit = self.ui.window().winit_window().await?;
            self.handle
                .set(Some(ShelfWindowHandle::from_window(&*winit)?));
            drop(winit);
            apply_shelf_window_style(
                &self.handle()?,
                StyleOpts {
                    backdrop: self.opts.backdrop,
                    ..StyleOpts::default()
                },
            )?;
            ensure!(!self.visible(), "HWND was displayed before native styling");

            if self.opts.measure {
                print_memory("created_hidden")?;
            }
            if self.opts.measure || self.opts.verify {
                CheckRun::new(self.clone(), tray, command)?.schedule(Stage::Open, 120);
            } else {
                println!("{DEFAULT_HOTKEY} or the tray menu toggles the shelf. Esc hides it.");
            }
            Ok(())
        }

        fn handle(&self) -> Result<ShelfWindowHandle> {
            self.handle
                .get()
                .context("shelf HWND is still being created")
        }

        fn hwnd(&self) -> HWND {
            self.handle
                .get()
                .and_then(|handle| handle.hwnd())
                .unwrap_or_default() as HWND
        }

        fn visible(&self) -> bool {
            unsafe { IsWindowVisible(self.hwnd()) != 0 }
        }

        fn toggle(self: &Rc<Self>) -> Result<()> {
            if self.handle.get().is_none() {
                return Ok(());
            }
            if self.shown.get() {
                self.hide();
                Ok(())
            } else {
                self.open()
            }
        }

        fn open(self: &Rc<Self>) -> Result<()> {
            self.hide_timer.stop();
            place_top_center(&self.handle()?, SIZE, MonitorChoice::Primary)?;
            let count = if self.opts.measure { 50 } else { 5 };
            self.ui.set_cards(slint::ModelRc::new(slint::VecModel::from(
                (1..=count)
                    .map(|i| format!("Item {i}").into())
                    .collect::<Vec<_>>(),
            )));
            if !self.started.get() {
                // Initialise Slint's redraw lifecycle. winit's first show uses SW_SHOWNOACTIVATE
                // with active=false. Subsequent Slint show calls would use SW_SHOW.
                self.ui.show()?;
                self.started.set(true);
            }
            set_visible(self.hwnd(), true)?;
            self.shown.set(true);
            self.ui.set_revealed(true);
            self.ui.window().request_redraw();

            // A non-activating HWND cannot receive normal keyboard events. Watch just Esc
            // while open and let the foreground application receive its key as usual.
            let weak = Rc::downgrade(self);
            self.escape_timer
                .start(TimerMode::Repeated, Duration::from_millis(16), move || {
                    if unsafe { GetAsyncKeyState(VK_ESCAPE.into()) } < 0 {
                        if let Some(shelf) = weak.upgrade() {
                            shelf.hide();
                        }
                    }
                });
            Ok(())
        }

        fn hide(self: &Rc<Self>) {
            self.shown.set(false);
            self.escape_timer.stop();
            self.ui.set_revealed(false);
            let weak = Rc::downgrade(self);
            self.hide_timer
                .start(TimerMode::SingleShot, ANIMATION, move || {
                    if let Some(shelf) = weak.upgrade() {
                        if let Err(error) = set_visible(shelf.hwnd(), false) {
                            shelf.fail(error);
                        }
                        shelf.ui.set_cards(slint::ModelRc::default());
                    }
                });
        }

        fn fail(&self, error: anyhow::Error) {
            self.error.set(Some(error));
            let _ = slint::quit_event_loop();
        }
    }

    fn set_visible(hwnd: HWND, visible: bool) -> Result<()> {
        let flags = if visible {
            SWP_SHOWWINDOW
        } else {
            SWP_HIDEWINDOW
        };
        win32(
            unsafe {
                SetWindowPos(
                    hwnd,
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                    0,
                    flags | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
                )
            },
            "SetWindowPos (visibility)",
        )
    }

    struct CheckRun {
        shelf: Rc<Shelf>,
        tray: HWND,
        command: u32,
        foreground: Cell<HWND>,
        pointer: Cell<Option<POINT>>,
        started: Instant,
    }

    #[derive(Clone, Copy)]
    enum Stage {
        Open,
        Visible,
        Clicked,
        Hidden,
        Hotkey,
        Tray,
    }

    impl CheckRun {
        fn new(shelf: Rc<Shelf>, tray: HWND, command: u32) -> Result<Rc<Self>> {
            let ui_thread = unsafe { GetCurrentThreadId() };
            let hwnd_thread = |hwnd| unsafe { GetWindowThreadProcessId(hwnd, ptr::null_mut()) };
            ensure!(
                hwnd_thread(tray) == ui_thread,
                "tray HWND is on another thread"
            );
            ensure!(
                hwnd_thread(shelf.hwnd()) == ui_thread,
                "shelf HWND is on another thread"
            );
            println!("shelf and tray HWNDs share UI thread {ui_thread}");
            Ok(Rc::new(Self {
                shelf,
                tray,
                command,
                foreground: Cell::new(ptr::null_mut()),
                pointer: Cell::new(None),
                started: Instant::now(),
            }))
        }

        fn schedule(self: Rc<Self>, stage: Stage, after_ms: u64) {
            Timer::single_shot(Duration::from_millis(after_ms), move || {
                match self.check(stage) {
                    Ok(Some((next, after))) => self.schedule(next, after),
                    Ok(None) => {
                        let _ = slint::quit_event_loop();
                    }
                    Err(error) => self.shelf.fail(error),
                }
            });
        }

        fn check(&self, stage: Stage) -> Result<Option<(Stage, u64)>> {
            let shelf = &self.shelf;
            let next = match stage {
                Stage::Open => {
                    if shelf.opts.verify {
                        verify_placement(shelf, MonitorChoice::UnderCursor, cursor()?)?;
                        self.capture_foreground()?;
                    }
                    shelf.open()?;
                    if shelf.opts.verify {
                        self.verify_foreground("immediately after initial show")?;
                    }
                    (Stage::Visible, 550)
                }
                Stage::Visible => {
                    ensure!(shelf.visible(), "shelf never became visible");
                    print_window(shelf.hwnd())?;
                    if shelf.opts.measure {
                        ensure!(shelf.ui.get_cards().row_count() == 50, "expected 50 cards");
                        print_memory("visible_50")?;
                    }
                    if shelf.opts.verify {
                        self.verify_foreground("after initial show")?;
                        verify_placement(shelf, MonitorChoice::Primary, POINT::default())?;
                        self.click_card()?;
                    }
                    (Stage::Clicked, 200)
                }
                Stage::Clicked => {
                    if shelf.opts.verify {
                        self.verify_foreground("after hover and click")?;
                        ensure!(
                            shelf.ui.get_first_card_hovered(),
                            "Slint did not receive hover"
                        );
                        ensure!(
                            shelf.ui.get_clicks() == 1,
                            "Slint did not receive the card click"
                        );
                        println!("Slint received SendInput hover and click");
                        self.restore_cursor();
                    }
                    shelf.hide();
                    (Stage::Hidden, 300)
                }
                Stage::Hidden => {
                    ensure!(
                        !shelf.visible(),
                        "shelf remained visible after hide animation"
                    );
                    if shelf.opts.measure {
                        win32(
                            unsafe { EmptyWorkingSet(GetCurrentProcess()) },
                            "EmptyWorkingSet",
                        )?;
                        print_memory("hidden_trimmed")?;
                    }
                    if !shelf.opts.verify {
                        return Ok(None);
                    }
                    self.capture_foreground()?;
                    send_hotkey()?;
                    (Stage::Hotkey, 340)
                }
                Stage::Hotkey => {
                    ensure!(shelf.visible(), "global hotkey did not reopen the shelf");
                    self.verify_foreground("after global hotkey reopen")?;
                    win32(
                        unsafe { PostMessageW(self.tray, WM_COMMAND, self.command as usize, 0) },
                        "PostMessageW (tray command)",
                    )?;
                    (Stage::Tray, 400)
                }
                Stage::Tray => {
                    ensure!(!shelf.visible(), "tray menu command did not hide the shelf");
                    self.verify_foreground("after tray menu command")?;
                    println!(
                        "Win32 tray WM_COMMAND toggled the shelf on the Slint event loop ({:?})",
                        self.started.elapsed()
                    );
                    return Ok(None);
                }
            };
            Ok(Some(next))
        }

        fn capture_foreground(&self) -> Result<()> {
            let foreground = unsafe { GetForegroundWindow() };
            ensure!(
                !foreground.is_null() && foreground != self.shelf.hwnd(),
                "verification needs a foreground window outside the shelf"
            );
            self.foreground.set(foreground);
            let app = foreground_app().map(|app| app.name);
            println!("foreground before show {foreground:p} process={app:?}");
            Ok(())
        }

        fn verify_foreground(&self, phase: &str) -> Result<()> {
            let actual = unsafe { GetForegroundWindow() };
            ensure!(
                actual == self.foreground.get(),
                "{phase}: foreground changed from {:p} to {actual:p}",
                self.foreground.get()
            );
            println!("{phase}: foreground unchanged ({actual:p})");
            Ok(())
        }

        fn click_card(&self) -> Result<()> {
            let hwnd = self.shelf.hwnd();
            let rect = window_rect(hwnd)?;
            let point = POINT {
                x: rect.left + (rect.right - rect.left) / 10,
                y: rect.top + (rect.bottom - rect.top) * 3 / 5,
            };
            ensure!(
                unsafe { WindowFromPoint(point) } == hwnd,
                "shelf card is covered by another window"
            );
            let mouse_activate = unsafe { SendMessageW(hwnd, WM_MOUSEACTIVATE, hwnd as usize, 0) };
            ensure!(
                mouse_activate == MA_NOACTIVATE as isize,
                "WM_MOUSEACTIVATE returned {mouse_activate}"
            );
            self.pointer.set(Some(cursor()?));
            let event = |flags| {
                let scale = |point, origin, size| unsafe {
                    let extent = i64::from(GetSystemMetrics(size));
                    let offset = i64::from(point) - i64::from(GetSystemMetrics(origin));
                    ((offset * 65536 + 32768) / extent) as i32
                };
                let mut input = INPUT {
                    r#type: INPUT_MOUSE,
                    ..Default::default()
                };
                input.Anonymous.mi = MOUSEINPUT {
                    dx: scale(point.x, SM_XVIRTUALSCREEN, SM_CXVIRTUALSCREEN),
                    dy: scale(point.y, SM_YVIRTUALSCREEN, SM_CYVIRTUALSCREEN),
                    dwFlags: flags,
                    ..Default::default()
                };
                input
            };
            send_input(&[
                event(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK),
                event(MOUSEEVENTF_LEFTDOWN),
                event(MOUSEEVENTF_LEFTUP),
            ])
        }

        fn restore_cursor(&self) {
            if let (Some(previous), Ok(current)) = (self.pointer.take(), cursor()) {
                if unsafe { WindowFromPoint(current) } == self.shelf.hwnd() {
                    unsafe { SetCursorPos(previous.x, previous.y) };
                }
            }
        }
    }

    impl Drop for CheckRun {
        fn drop(&mut self) {
            self.restore_cursor();
        }
    }

    fn send_hotkey() -> Result<()> {
        let keyboard = |vk, dw_flags| {
            let mut input = INPUT {
                r#type: INPUT_KEYBOARD,
                ..Default::default()
            };
            input.Anonymous.ki = KEYBDINPUT {
                wVk: vk,
                dwFlags: dw_flags,
                ..Default::default()
            };
            input
        };
        let key = u16::from(b'V');
        ensure!(
            [VK_CONTROL, VK_SHIFT, key]
                .into_iter()
                .all(|vk| unsafe { GetAsyncKeyState(vk.into()) >= 0 }),
            "release Ctrl, Shift and V before running verification"
        );
        send_input(&[
            keyboard(VK_CONTROL, 0),
            keyboard(VK_SHIFT, 0),
            keyboard(key, 0),
            keyboard(key, KEYEVENTF_KEYUP),
            keyboard(VK_SHIFT, KEYEVENTF_KEYUP),
            keyboard(VK_CONTROL, KEYEVENTF_KEYUP),
        ])
    }

    fn send_input(input: &[INPUT]) -> Result<()> {
        let count = unsafe {
            SendInput(
                input.len() as u32,
                input.as_ptr(),
                mem::size_of::<INPUT>() as i32,
            )
        };
        ensure!(
            count as usize == input.len(),
            "SendInput accepted {count}/{} events ({})",
            input.len(),
            std::io::Error::last_os_error()
        );
        Ok(())
    }

    fn cursor() -> Result<POINT> {
        let mut point = POINT::default();
        win32(unsafe { GetCursorPos(&mut point) }, "GetCursorPos")?;
        Ok(point)
    }

    fn verify_placement(shelf: &Shelf, choice: MonitorChoice, point: POINT) -> Result<()> {
        if choice != MonitorChoice::Primary {
            place_top_center(&shelf.handle()?, SIZE, choice)?;
        }
        let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
        let mut info = MONITORINFO {
            cbSize: mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        win32(
            unsafe { GetMonitorInfoW(monitor, &mut info) },
            "GetMonitorInfoW (check)",
        )?;
        let dpi = unsafe { GetDpiForWindow(shelf.hwnd()) };
        let work = info.rcWork;
        let area = Rect::new(
            work.left,
            work.top,
            (work.right - work.left) as u32,
            (work.bottom - work.top) as u32,
        );
        let expected = cloudwind_platform::top_center_rect(area, SIZE, dpi as f32 / 96.0);
        let actual = window_rect(shelf.hwnd())?;
        ensure!(
            actual.left == expected.x
                && actual.top == expected.y
                && i64::from(actual.right) == expected.right()
                && i64::from(actual.bottom) == expected.bottom(),
            "{choice:?} expected {expected:?}, got ({}, {})-({}, {})",
            actual.left,
            actual.top,
            actual.right,
            actual.bottom
        );
        println!("placement {choice:?}: {expected:?} dpi={dpi}");
        Ok(())
    }

    fn window_rect(hwnd: HWND) -> Result<RECT> {
        let mut rect = RECT::default();
        win32(unsafe { GetWindowRect(hwnd, &mut rect) }, "GetWindowRect")?;
        Ok(rect)
    }

    fn print_window(hwnd: HWND) -> Result<()> {
        let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        let wanted = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
        ensure!(
            ex & wanted == wanted && ex & WS_EX_APPWINDOW == 0,
            "unexpected extended style {ex:#x}"
        );
        let attribute = |attribute| {
            let mut value = 0_i32;
            let hr = unsafe {
                DwmGetWindowAttribute(
                    hwnd,
                    attribute,
                    (&raw mut value).cast(),
                    mem::size_of_val(&value) as u32,
                )
            };
            if hr >= 0 {
                format!("{value}")
            } else {
                format!("unavailable ({hr:#x})")
            }
        };
        let backdrop = attribute(DWMWA_SYSTEMBACKDROP_TYPE as u32);
        let corners = attribute(DWMWA_WINDOW_CORNER_PREFERENCE as u32);
        println!("style={ex:#010x} DWM backdrop={backdrop} corners={corners}");
        Ok(())
    }

    fn print_memory(stage: &str) -> Result<()> {
        let mut counters = PROCESS_MEMORY_COUNTERS_EX2::default();
        let size = mem::size_of_val(&counters) as u32;
        counters.cb = size;
        let (private, working, private_working) = if unsafe {
            GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut counters).cast(), size)
        } != 0
        {
            (
                counters.PrivateUsage,
                counters.WorkingSetSize,
                Some(counters.PrivateWorkingSetSize),
            )
        } else {
            let mut ex = PROCESS_MEMORY_COUNTERS_EX::default();
            let size = mem::size_of_val(&ex) as u32;
            ex.cb = size;
            win32(
                unsafe { GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut ex).cast(), size) },
                "GetProcessMemoryInfo",
            )?;
            (ex.PrivateUsage, ex.WorkingSetSize, None)
        };
        let private_working =
            private_working.map_or("unavailable".into(), |bytes| bytes.to_string());
        println!("memory {stage}: private={private} working_set={working} private_working_set={private_working}");
        Ok(())
    }

    fn win32(ok: i32, op: &str) -> Result<()> {
        if ok == 0 {
            return Err(anyhow!("{op}: {}", std::io::Error::last_os_error()));
        }
        Ok(())
    }
}
