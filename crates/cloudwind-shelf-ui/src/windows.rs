//! Keep winit in charge of window events and use Win32 per-pixel alpha for presentation.

use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};

use cloudwind_platform::{LayeredSurface, ShelfWindowHandle, Size};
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
    Window,
};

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
    surface: RefCell<LayeredSurface>,
    on_error: Box<dyn Fn(anyhow::Error)>,
}

impl NotchSurface {
    pub fn attach(
        winit: &WinitWindow,
        native: &ShelfWindowHandle,
        on_error: impl Fn(anyhow::Error) + 'static,
    ) -> anyhow::Result<Rc<Self>> {
        let notch = Rc::new(Self {
            id: winit.id(),
            surface: RefCell::new(LayeredSurface::new(native)?),
            on_error: Box::new(on_error),
        });
        NOTCH.with_borrow_mut(|slot| *slot = Rc::downgrade(&notch));
        Ok(notch)
    }

    pub fn present(&self, window: &Window) -> anyhow::Result<()> {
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
        let frame = window.take_snapshot()?;
        surface.present_rgba(
            Size {
                width: frame.width(),
                height: frame.height(),
            },
            frame.as_bytes(),
        )?;
        Ok(())
    }

    pub fn release_buffer(&self) {
        self.surface.borrow_mut().release_buffer();
    }
}

struct LayeredRedraw;

impl CustomApplicationHandler for LayeredRedraw {
    fn window_event(
        &mut self,
        _: &ActiveEventLoop,
        id: WindowId,
        winit: Option<&WinitWindow>,
        window: Option<&Window>,
        event: &WindowEvent,
    ) -> EventResult {
        if matches!(event, WindowEvent::RedrawRequested) {
            let notch = NOTCH
                .with_borrow(Weak::upgrade)
                .filter(|notch| notch.id == id);
            if let (Some(notch), Some(window), Some(winit)) = (notch, window, winit) {
                if winit.is_visible() == Some(true) {
                    if let Err(error) = notch.present(window) {
                        (notch.on_error)(error);
                    }
                }
            }
        }
        // Slint still clears its pending-redraw flag and tracks dirty properties.
        // Softbuffer writes to the HWND's GDI DC, while DWM shows the layered bitmap.
        EventResult::Propagate
    }
}
