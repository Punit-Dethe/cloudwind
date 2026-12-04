use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};

use slint::{ComponentHandle, Timer, TimerMode, Weak};
#[cfg(windows)]
use slint::winit_030::WinitWindowAccessor;

use crate::ShelfWindow;

const FRAME: Duration = Duration::from_millis(16);

pub struct NotchMotion {
    ui: Weak<ShelfWindow>,
    state: RefCell<Motion>,
    timer: Timer,
    last_frame: Cell<Instant>,
    on_closed: Box<dyn Fn()>,
}

impl NotchMotion {
    pub fn new(ui: &ShelfWindow, on_closed: impl Fn() + 'static) -> Rc<Self> {
        let motion = Rc::new(Self {
            ui: ui.as_weak(),
            state: RefCell::new(Motion::default()),
            timer: Timer::default(),
            last_frame: Cell::new(Instant::now()),
            on_closed: Box::new(on_closed),
        });
        let weak = Rc::downgrade(&motion);
        ui.on_shelf_width_changed(move || {
            if let Some(motion) = weak.upgrade() {
                motion.resize();
            }
        });
        motion
    }

    /// Retarget from the current position and velocity. A fresh reveal starts from a pill.
    pub fn open(self: &Rc<Self>, reduced_motion: bool) {
        let Some(ui) = self.ui.upgrade() else { return };
        let mut state = self.state.borrow_mut();
        if !state.mapped {
            state.width = Spring::at(ui.get_shelf_width());
        }
        state.open = true;
        state.mapped = true;
        state.reduced = reduced_motion;
        state.fade_target = 1.0;
        state.width.target = ui.get_shelf_width();
        state.reveal.target = 1.0;
        if reduced_motion {
            state.reveal = Spring::at(1.0);
            state.width = Spring::at(state.width.target);
        }
        state.apply(&ui);
        drop(state);
        self.start();
    }

    pub fn close(self: &Rc<Self>) {
        let mut state = self.state.borrow_mut();
        state.open = false;
        state.reveal.target = 0.0;
        state.fade_target = 0.0;
        drop(state);
        self.start();
    }

    pub fn stop(&self) {
        self.timer.stop();
        *self.state.borrow_mut() = Motion::default();
    }

    fn resize(self: &Rc<Self>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let mut state = self.state.borrow_mut();
        if !state.open {
            return;
        }
        state.width.target = ui.get_shelf_width();
        if state.reduced {
            state.width = Spring::at(state.width.target);
            state.apply(&ui);
            return;
        }
        drop(state);
        self.start();
    }

    fn start(self: &Rc<Self>) {
        if self.timer.running() {
            return;
        }
        self.last_frame.set(Instant::now());
        let weak = Rc::downgrade(self);
        self.timer.start(TimerMode::Repeated, FRAME, move || {
            if let Some(motion) = weak.upgrade() {
                motion.tick();
            }
        });
    }

    fn tick(&self) {
        let Some(ui) = self.ui.upgrade() else {
            self.timer.stop();
            return;
        };
        let now = Instant::now();
        let dt = (now - self.last_frame.replace(now)).as_secs_f32();
        let mut state = self.state.borrow_mut();
        let settled = state.advance(dt);
        let closed = settled && !state.open;
        state.apply(&ui);
        drop(state);
        // The animation timer already throttles these frames. Submit directly to
        // winit so the renderer's own idle redraw throttle cannot defer a tick.
        #[cfg(windows)]
        ui.window().with_winit_window(|window| window.request_redraw());
        if settled {
            self.timer.stop();
        }
        if closed {
            self.stop();
            (self.on_closed)();
        }
    }
}

#[derive(Default)]
struct Motion {
    mapped: bool,
    open: bool,
    reduced: bool,
    reveal: Spring,
    width: Spring,
    fade: f32,
    fade_target: f32,
}

impl Motion {
    fn advance(&mut self, dt: f32) -> bool {
        if self.reduced {
            let diff = self.fade_target - self.fade;
            self.fade += diff.clamp(-dt / 0.12, dt / 0.12);
            return self.fade == self.fade_target;
        }

        let (omega, damping) = if self.open { (23.0, 0.76) } else { (28.0, 1.0) };
        self.reveal.advance(dt, omega, damping);
        if self.reveal.value < 0.0 {
            self.reveal.value = 0.0;
            self.reveal.velocity = 0.0;
        }
        self.width.advance(dt, 23.0, 0.76);
        let reveal_done = self.reveal.settle(0.004, 0.12);
        let width_done = self.width.settle(0.7, 24.0);
        reveal_done && (width_done || !self.open)
    }

    fn apply(&self, ui: &ShelfWindow) {
        ui.set_notch_reveal(self.reveal.value);
        ui.set_notch_width(self.width.value);
        ui.set_notch_opacity(if self.reduced { self.fade } else { 1.0 });
    }
}

#[derive(Default)]
struct Spring {
    value: f32,
    velocity: f32,
    target: f32,
}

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

        motion.open = false;
        motion.reveal.target = 0.0;
        let mut previous = 1.0;
        for _ in 0..18 {
            done = motion.advance(1.0 / 60.0);
            assert!((0.0..=previous).contains(&motion.reveal.value));
            previous = motion.reveal.value;
        }
        assert!(done && previous == 0.0);
    }
}
