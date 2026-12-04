//! Keep winit in charge of window events and use Win32 per-pixel alpha for presentation.

use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    sync::mpsc::{self, SyncSender},
    thread::{self, JoinHandle},
    time::Instant,
};

use cloudwind_platform::{
    wait_for_compositor_frame, LayeredSurface, Rect, ShelfWindowHandle, Size,
};
use slint::{
    winit_030::{
        winit::{
            event::WindowEvent,
            event_loop::ActiveEventLoop,
            platform::windows::WindowAttributesExtWindows,
            window::{Window as WinitWindow, WindowId},
        },
        CustomApplicationHandler, EventResult, WinitWindowAccessor,
    },
    ComponentHandle, Window,
};

use crate::{NotchMotion, ShelfWindow};

pub fn select_notch_backend() -> anyhow::Result<()> {
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .with_winit_window_attributes_hook(|attrs| {
            attrs
                .with_visible(false)
                .with_active(false)
                .with_transparent(false)
                .with_skip_taskbar(true)
                .with_drag_and_drop(false)
        })
        .with_winit_custom_application_handler(LayeredRedraw)
        .select()?;
    Ok(())
}

thread_local! {
    static NOTCH: RefCell<Weak<NotchSurface>> = const { RefCell::new(Weak::new()) };
}

pub struct NotchSurface {
    id: WindowId,
    ui: slint::Weak<ShelfWindow>,
    surface: RefCell<LayeredSurface>,
    motion: RefCell<Weak<NotchMotion>>,
    frame_pending: Cell<bool>,
    clock: Option<SyncSender<()>>,
    clock_thread: Option<JoinHandle<()>>,
    on_error: Box<dyn Fn(anyhow::Error)>,
}

impl NotchSurface {
    pub fn attach(
        ui: &ShelfWindow,
        winit: &WinitWindow,
        native: &ShelfWindowHandle,
        on_error: impl Fn(anyhow::Error) + 'static,
    ) -> anyhow::Result<Rc<Self>> {
        let surface = LayeredSurface::new(native)?;
        let id = winit.id();
        let (clock, requests) = mpsc::sync_channel(1);
        let clock_thread = thread::Builder::new()
            .name("shelf-compositor".into())
            .spawn(move || {
                while requests.recv().is_ok() {
                    let frame = wait_for_compositor_frame();
                    if slint::invoke_from_event_loop(move || {
                        if let Some(notch) = notch_for(id) {
                            notch.frame(frame);
                        }
                    })
                    .is_err()
                    {
                        break;
                    }
                }
            })?;
        let notch = Rc::new(Self {
            id,
            ui: ui.as_weak(),
            surface: RefCell::new(surface),
            motion: RefCell::new(Weak::new()),
            frame_pending: Cell::new(false),
            clock: Some(clock),
            clock_thread: Some(clock_thread),
            on_error: Box::new(on_error),
        });
        NOTCH.with_borrow_mut(|slot| *slot = Rc::downgrade(&notch));
        Ok(notch)
    }

    pub(crate) fn set_motion(&self, motion: Weak<NotchMotion>) {
        self.motion.replace(motion);
    }

    pub(crate) fn request_frame(&self) {
        if !self.frame_pending.replace(true) {
            if let Some(clock) = &self.clock {
                let _ = clock.try_send(());
            }
        }
    }

    fn frame(&self, now: Instant) {
        self.frame_pending.set(false);
        let motion = self.motion.borrow().upgrade();
        let animate = motion.is_some_and(|motion| motion.advance_frame(now));
        if let Some(ui) = self.ui.upgrade() {
            let visible = ui.window().with_winit_window(WinitWindow::is_visible);
            if visible == Some(Some(true)) {
                if let Err(error) = self.present(&ui) {
                    (self.on_error)(error);
                }
            }
        }
        if animate {
            self.request_frame();
        }
    }

    pub fn present(&self, ui: &ShelfWindow) -> anyhow::Result<()> {
        let window = ui.window();
        let size = window.size();
        let current_geometry = window.with_winit_window(|winit| {
            let physical = winit.inner_size();
            physical.width == size.width && physical.height == size.height
        });
        if current_geometry != Some(true) {
            // Winit dispatches resize and DPI events after a native monitor move.
            // Wait for those events instead of resizing the HWND with an old frame.
            return Ok(());
        }
        let Ok(mut surface) = self.surface.try_borrow_mut() else {
            return Ok(()); // A synchronous window notification during presentation.
        };
        let scale = window.scale_factor();
        // Include the antialiased fringe. All shelf contents are clipped inside
        // the notch, including menus and the toast.
        let half_width = ui.get_visible_notch_width() * scale / 2.0;
        let center = size.width as f32 / 2.0;
        let left = (center - half_width).floor() as i32 - 2;
        let right = (center + half_width).ceil() as i32 + 2;
        let bottom = (ui.get_visible_notch_height() * scale).ceil() as u32 + 2;
        let frame = window.take_snapshot()?;
        surface.present_rgba(
            Size {
                width: frame.width(),
                height: frame.height(),
            },
            frame.as_bytes(),
            Rect::new(left, 0, (right - left) as u32, bottom),
        )?;
        Ok(())
    }

    pub fn release_buffer(&self) {
        self.surface.borrow_mut().release_buffer();
    }
}

impl Drop for NotchSurface {
    fn drop(&mut self) {
        self.clock.take();
        if let Some(clock_thread) = self.clock_thread.take() {
            let _ = clock_thread.join();
        }
    }
}

fn notch_for(id: WindowId) -> Option<Rc<NotchSurface>> {
    NOTCH
        .with_borrow(Weak::upgrade)
        .filter(|notch| notch.id == id)
}

struct LayeredRedraw;

impl CustomApplicationHandler for LayeredRedraw {
    fn window_event(
        &mut self,
        _: &ActiveEventLoop,
        id: WindowId,
        winit: Option<&WinitWindow>,
        _: Option<&Window>,
        event: &WindowEvent,
    ) -> EventResult {
        if matches!(event, WindowEvent::RedrawRequested)
            && winit.is_some_and(|window| window.is_visible() == Some(true))
        {
            if let Some(notch) = notch_for(id) {
                notch.request_frame();
            }
        }
        // Slint still clears its pending-redraw flag and tracks dirty properties.
        // Softbuffer writes to the HWND's GDI DC, while DWM shows the layered bitmap.
        EventResult::Propagate
    }
}
