#[cfg(windows)]
use {
    crate::{windows::NotchSurface, ShelfWindow},
    slint::{ComponentHandle, Weak},
    std::{
        cell::{Cell, RefCell},
        rc::Rc,
        time::Instant,
    },
};

#[cfg(windows)]
pub struct NotchMotion {
    ui: Weak<ShelfWindow>,
    state: RefCell<Motion>,
    surface: Rc<NotchSurface>,
    last_frame: Cell<Option<Instant>>,
    on_closed: Box<dyn Fn()>,
}

#[cfg(windows)]
impl NotchMotion {
    pub fn new(
        ui: &ShelfWindow,
        surface: Rc<NotchSurface>,
        on_closed: impl Fn() + 'static,
    ) -> Rc<Self> {
        let motion = Rc::new(Self {
            ui: ui.as_weak(),
            state: RefCell::new(Motion::default()),
            surface,
            last_frame: Cell::new(None),
            on_closed: Box::new(on_closed),
        });
        motion.surface.set_motion(Rc::downgrade(&motion));
        let weak = Rc::downgrade(&motion);
        ui.on_shelf_width_changed(move || {
            if let Some(motion) = weak.upgrade() {
                motion.resize();
            }
        });
        motion
    }

    /// Retarget from the current position and velocity. A fresh reveal starts from a pill.
    pub fn open(&self, reduced_motion: bool) {
        let Some(ui) = self.ui.upgrade() else { return };
        let mut state = self.state.borrow_mut();
        if !state.mapped {
            state.width = Spring::at(ui.get_shelf_along());
        }
        state.open = true;
        state.closing_fade = false;
        state.mapped = true;
        state.reduced = reduced_motion;
        state.fade_target = 1.0;
        state.width.target = ui.get_shelf_along();
        state.reveal.target = 1.0;
        if reduced_motion {
            state.reveal = Spring::at(1.0);
            state.width = Spring::at(state.width.target);
        }
        state.apply(&ui);
        drop(state);
        self.start();
    }

    pub fn close(&self) {
        self.close_with_preview(false);
    }

    pub fn close_with_preview(&self, has_preview: bool) {
        let mut state = self.state.borrow_mut();
        state.begin_close(has_preview);
        drop(state);
        self.start();
    }

    pub fn stop(&self) {
        self.last_frame.set(None);
        *self.state.borrow_mut() = Motion::default();
    }

    fn resize(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let mut state = self.state.borrow_mut();
        if !state.open {
            return;
        }
        state.width.target = ui.get_shelf_along();
        if state.reduced {
            state.width = Spring::at(state.width.target);
            state.apply(&ui);
            return;
        }
        drop(state);
        self.start();
    }

    fn start(&self) {
        if self.last_frame.get().is_none() {
            self.last_frame.set(Some(Instant::now()));
        }
        self.surface.request_frame();
    }

    pub(crate) fn is_running(&self) -> bool {
        self.last_frame.get().is_some()
    }

    pub(crate) fn advance_frame(&self, now: Instant) {
        let (Some(ui), Some(last)) = (self.ui.upgrade(), self.last_frame.get()) else {
            return;
        };
        // A compositor tick can already be queued when an idle spring retargets.
        let dt = now.saturating_duration_since(last).as_secs_f32();
        let mut state = self.state.borrow_mut();
        let settled = state.advance(dt);
        let closed = settled && !state.open;
        self.last_frame.set((!settled).then_some(now.max(last)));
        state.apply(&ui);
        drop(state);
        if closed {
            self.stop();
            (self.on_closed)();
        }
    }
}

#[cfg(any(windows, test))]
#[derive(Default)]
struct Motion {
    #[cfg(windows)]
    mapped: bool,
    open: bool,
    reduced: bool,
    closing_fade: bool,
    reveal: Spring,
    width: Spring,
    fade: f32,
    fade_target: f32,
}

#[cfg(any(windows, test))]
impl Motion {
    fn begin_close(&mut self, has_preview: bool) {
        self.open = false;
        self.closing_fade = has_preview;
        if has_preview && !self.reduced {
            self.fade = 1.0;
        }
        self.reveal.target = 0.0;
        self.fade_target = 0.0;
    }

    fn advance(&mut self, dt: f32) -> bool {
        if self.reduced || self.closing_fade {
            let diff = self.fade_target - self.fade;
            self.fade += diff.clamp(-dt / 0.12, dt / 0.12);
            return self.fade == self.fade_target;
        }

        let (omega, damping) = if self.open { (28.0, 0.75) } else { (36.0, 1.0) };
        self.reveal.advance(dt, omega, damping);
        if self.reveal.value < 0.0 {
            self.reveal.value = 0.0;
            self.reveal.velocity = 0.0;
        }
        self.width.advance(dt, 28.0, 0.75);
        let reveal_done = self.reveal.settle(0.004, 0.12);
        let width_done = self.width.settle(0.7, 24.0);
        reveal_done && (width_done || !self.open)
    }

    #[cfg(windows)]
    fn apply(&self, ui: &ShelfWindow) {
        ui.set_notch_reveal(self.reveal.value);
        ui.set_notch_width(self.width.value);
        ui.set_notch_opacity(if self.reduced || self.closing_fade {
            self.fade
        } else {
            1.0
        });
    }
}

#[cfg(any(windows, test))]
#[derive(Default)]
struct Spring {
    value: f32,
    velocity: f32,
    target: f32,
}

#[cfg(any(windows, test))]
impl Spring {
    fn at(value: f32) -> Self {
        Self {
            value,
            velocity: 0.0,
            target: value,
        }
    }

    /// Exact solution of x'' + 2 ζω x' + ω²(x - target) = 0 for a fixed target
    /// during this frame. It remains stable after skipped frames or modal dispatch.
    fn advance(&mut self, dt: f32, omega: f32, damping: f32) {
        let displacement = self.value - self.target;
        let decay = omega * damping;
        let envelope = (-decay * dt).exp();
        let slope = self.velocity + decay * displacement;
        let (next, derivative) = if damping == 1.0 {
            (displacement + slope * dt, slope)
        } else {
            let frequency = omega * (1.0 - damping * damping).sqrt();
            let (sin, cos) = (frequency * dt).sin_cos();
            (
                displacement * cos + slope * sin / frequency,
                -displacement * frequency * sin + slope * cos,
            )
        };
        self.value = self.target + next * envelope;
        self.velocity = (derivative - decay * next) * envelope;
    }

    fn settle(&mut self, distance: f32, velocity: f32) -> bool {
        if (self.value - self.target).abs() < distance && self.velocity.abs() < velocity {
            *self = Self::at(self.target);
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reveal_overshoots_and_settles_then_close_shrinks_monotonically() {
        let mut motion = Motion {
            open: true,
            reveal: Spring {
                target: 1.0,
                ..Spring::default()
            },
            ..Motion::default()
        };
        let mut peak = 0.0f32;
        let mut done = false;
        for _ in 0..27 {
            done = motion.advance(1.0 / 60.0);
            peak = peak.max(motion.reveal.value);
        }
        assert!(done && (1.02..1.04).contains(&peak));

        motion.begin_close(false);
        let mut previous = 1.0;
        for _ in 0..18 {
            done = motion.advance(1.0 / 60.0);
            assert!((0.0..=previous).contains(&motion.reveal.value));
            previous = motion.reveal.value;
        }
        assert!(done && previous == 0.0);
    }

    #[test]
    fn close_with_preview_fades_without_moving_the_notch() {
        let mut motion = Motion {
            open: true,
            reveal: Spring::at(0.9),
            width: Spring::at(512.0),
            ..Motion::default()
        };
        motion.begin_close(true);
        assert!(!motion.advance(0.06));
        assert_eq!(motion.fade, 0.5);
        assert_eq!(motion.reveal.value, 0.9);
        assert_eq!(motion.width.value, 512.0);
        assert!(motion.advance(0.06));
        assert_eq!(motion.fade, 0.0);
    }
}
