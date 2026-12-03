#[cfg(not(windows))]
fn main() {
    eprintln!("The native drag spike runs on Windows.");
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    windows_example::run()
}

#[cfg(windows)]
mod windows_example {
    use std::{
        cell::{Cell, RefCell},
        fs,
        path::PathBuf,
        rc::Rc,
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        },
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    use anyhow::Context;
    use cloudwind_platform::{
        create_hot_zone, register_drop_target, start_drag, DragPayload, DropGuard, DropSink, Edge,
        HotZone, Image, IncomingDrag, Point, ShelfWindowHandle,
    };
    use slint::{
        platform::{PointerEventButton, WindowEvent},
        winit_030::{winit::platform::windows::WindowAttributesExtWindows, WinitWindowAccessor},
        ComponentHandle, LogicalPosition, Timer,
    };

    slint::slint! {
        #[edition = "1.19"]
        component DragCard inherits Rectangle {
            in property <string> label;
            callback drag-requested();
            background: touch.pressed ? #314b67 : #24364a;
            border-radius: 8px;

            Text {
                text: root.label;
                color: #f0f4f8;
                font-size: 18px;
                horizontal-alignment: center;
                vertical-alignment: center;
            }
            touch := TouchArea {
                property <bool> armed: false;
                property <length> press-x;
                property <length> press-y;
                mouse-cursor: grab;
                pointer-event(event) => {
                    if event.button == PointerEventButton.left {
                        self.armed = event.kind == PointerEventKind.down;
                        self.press-x = self.mouse-x;
                        self.press-y = self.mouse-y;
                    }
                }
                moved => {
                    if self.armed && self.pressed
                        && (abs(self.mouse-x - self.press-x) >= 8px
                            || abs(self.mouse-y - self.press-y) >= 8px) {
                        self.armed = false;
                        root.drag-requested();
                    }
                }
            }
        }

        export component DragSpike inherits Window {
            callback drag-file();
            callback drag-text();
            title: "Cloudwind Native Drag Spike";
            preferred-width: 460px;
            preferred-height: 250px;
            background: #141c25;

            VerticalLayout {
                padding: 16px;
                spacing: 12px;
                HorizontalLayout {
                    spacing: 12px;
                    height: 80px;
                    DragCard {
                        label: "Drag file";
                        drag-requested => { root.drag-file(); }
                    }
                    DragCard {
                        label: "Drag text";
                        drag-requested => { root.drag-text(); }
                    }
                }
                Rectangle {
                    border-width: 1px;
                    border-radius: 8px;
                    border-color: #6487ad;
                    Text {
                        text: "Drop a file, text, link or image here";
                        color: #dde7f1;
                        horizontal-alignment: center;
                        vertical-alignment: center;
                    }
                }
            }
        }
    }

    pub fn run() -> anyhow::Result<()> {
        slint::BackendSelector::new()
            .backend_name("winit".into())
            .with_winit_window_attributes_hook(|attributes| attributes.with_drag_and_drop(false))
            .select()?;

        let file = SampleFile::new()?;
        let ui = DragSpike::new()?;
        ui.show()?;

        let pending = Rc::new(Cell::new(false));
        let file_window = ui.as_weak();
        let file_pending = pending.clone();
        let path = file.path.clone();
        ui.on_drag_file(move || {
            queue_drag(
                &file_window,
                &file_pending,
                DragPayload::Files(vec![path.clone()]),
                true,
            );
        });
        let text_window = ui.as_weak();
        ui.on_drag_text(move || {
            queue_drag(
                &text_window,
                &pending,
                DragPayload::Text("Cloudwind plain text ☁".into()),
                false,
            );
        });

        let registration = Rc::new(RefCell::new(None));
        let startup_result = registration.clone();
        let startup_ui = ui.clone_strong();
        let smoke = std::env::args().any(|arg| arg == "--smoke");
        slint::spawn_local(async move {
            let result = register(&startup_ui).await;
            let failed = result.is_err();
            *startup_result.borrow_mut() = Some(result);
            if failed {
                let _ = slint::quit_event_loop();
                return;
            }
            println!("ready: drag cards or drop onto the window. Hot zone is at the top center.");
            if smoke {
                Timer::single_shot(Duration::from_millis(400), || {
                    println!("smoke: Slint event loop ticked");
                    let _ = slint::quit_event_loop();
                });
            }
        })?;
        slint::run_event_loop()?;
        let _guards = registration
            .borrow_mut()
            .take()
            .context("spike registration did not run")??;
        Ok(())
    }

    async fn register(window: &DragSpike) -> anyhow::Result<(DropGuard, HotZone)> {
        let winit = window.window().winit_window().await?;
        let handle = ShelfWindowHandle::from_window(winit.as_ref())?;
        let target = register_drop_target(&handle, Arc::new(LogDrops::default()))?;
        let hot_zone = create_hot_zone(
            Edge::Top,
            3,
            Box::new(|| println!("hot zone: drag entered")),
        )?;
        Ok((target, hot_zone))
    }

    fn native_handle(window: &DragSpike) -> anyhow::Result<ShelfWindowHandle> {
        let handle = window
            .window()
            .with_winit_window(ShelfWindowHandle::from_window)
            .context("Slint did not create a winit window")??;
        Ok(handle)
    }

    fn queue_drag(
        window: &slint::Weak<DragSpike>,
        pending: &Rc<Cell<bool>>,
        payload: DragPayload,
        with_preview: bool,
    ) {
        if pending.replace(true) {
            return;
        }
        let window = window.clone();
        let pending = pending.clone();
        // Let Slint finish dispatching TouchArea::moved before entering OLE's modal loop.
        Timer::single_shot(Duration::ZERO, move || {
            let Some(window) = window.upgrade() else {
                pending.set(false);
                return;
            };
            let result = native_handle(&window).and_then(|handle| {
                let preview = with_preview.then(|| Image {
                    width: 72,
                    height: 44,
                    rgba: [61, 132, 184, 230].repeat(72 * 44),
                });
                println!(
                    "source begin: {}",
                    if with_preview { "file" } else { "text" }
                );
                Ok(start_drag(&handle, payload, preview)?)
            });
            println!("source result: {result:?}");
            // OLE consumes the mouse-up or Escape. Release Slint's implicit pointer grab.
            window
                .window()
                .dispatch_event(WindowEvent::PointerReleased {
                    position: LogicalPosition::new(-1.0, -1.0),
                    button: PointerEventButton::Left,
                });
            pending.set(false);
            Timer::single_shot(Duration::from_millis(20), || println!("event loop resumed"));
        });
    }

    #[derive(Default)]
    struct LogDrops {
        logged_over: AtomicBool,
    }

    impl DropSink for LogDrops {
        fn on_enter(&self, drag: IncomingDrag) {
            self.logged_over.store(false, Ordering::Relaxed);
            println!("drop enter: {drag:?}");
        }

        fn on_over(&self, pos: Point) {
            if !self.logged_over.swap(true, Ordering::Relaxed) {
                println!("drop over: {pos:?}");
            }
        }

        fn on_leave(&self) {
            println!("drop leave");
        }

        fn on_drop(&self, drag: IncomingDrag, pos: Point) {
            println!("drop received at {pos:?}: {drag:?}");
        }
    }

    struct SampleFile {
        path: PathBuf,
        directory: PathBuf,
    }

    impl SampleFile {
        fn new() -> anyhow::Result<Self> {
            let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
            let directory =
                std::env::temp_dir().join(format!("cloudwind-drag-{}-{now}", std::process::id()));
            fs::create_dir(&directory)?;
            let file = Self {
                path: directory.join("Cloudwind drag sample.txt"),
                directory,
            };
            fs::write(&file.path, "Cloudwind native file drag sample\r\n")?;
            Ok(file)
        }
    }

    impl Drop for SampleFile {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.path);
            let _ = fs::remove_dir(&self.directory);
        }
    }
}
