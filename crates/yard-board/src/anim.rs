//! `Spring`: a single-child container that draws its child offset, faded and
//! unfolding from an origin, driven by a damped spring on the frame clock.
//!
//! It never scales its child. GTK lays out and rasterizes text afresh at
//! every new scale, and Pango keeps each scaled font for the life of the
//! process: a scaled open cost the board half a second of CPU, more with every
//! open, and its memory grew by about 15 MB each time.

use gtk::glib;
use gtk::graphene::{Point, Rect};
use gtk::gsk::RoundedRect;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use std::cell::{Cell, RefCell};

#[derive(Clone, Copy, Debug)]
pub struct Motion {
    /// How much of the child shows at progress 0, as a share of its size,
    /// unfolding from the origin. 1.0 shows all of it throughout.
    pub from_reveal: f64,
    /// Vertical offset at progress 0, in pixels.
    pub from_dy: f64,
    pub stiffness: f64,
    pub damping: f64,
}

impl Motion {
    pub const PANEL: Motion = Motion { from_reveal: 0.45, from_dy: 26.0, stiffness: 340.0, damping: 24.0 };
    pub const TILE: Motion = Motion { from_reveal: 1.0, from_dy: 12.0, stiffness: 420.0, damping: 26.0 };
    /// A tile's nudge when its task starts.
    pub const NUDGE: Motion = Motion { from_reveal: 1.0, from_dy: 4.0, stiffness: 600.0, damping: 18.0 };
}

/// Room the panel's shadow takes outside it (`box-shadow` in style.css).
const SHADOW: f32 = 72.0;
/// The panel's corner radius in style.css.
const RADIUS: f32 = 16.0;

mod imp {
    use super::*;

    pub struct Spring {
        pub progress: Cell<f64>,
        pub velocity: Cell<f64>,
        pub target: Cell<f64>,
        pub motion: Cell<Motion>,
        /// Origin of the scale, in the child's coordinates.
        pub origin: Cell<(f64, f64)>,
        pub last_frame: Cell<i64>,
        /// Frame time (us) before which the animation holds still.
        pub start_at: Cell<i64>,
        pub delay_us: Cell<i64>,
        pub ticking: Cell<bool>,
        /// Closing uses a quick ease instead of the spring.
        pub closing: Cell<Option<(i64, f64)>>,
        pub on_done: RefCell<Option<Box<dyn Fn()>>>,
    }

    impl Default for Spring {
        fn default() -> Self {
            Spring {
                progress: Cell::new(1.0),
                velocity: Cell::new(0.0),
                target: Cell::new(1.0),
                motion: Cell::new(Motion::PANEL),
                origin: Cell::new((0.0, 0.0)),
                last_frame: Cell::new(0),
                start_at: Cell::new(0),
                delay_us: Cell::new(0),
                ticking: Cell::new(false),
                closing: Cell::new(None),
                on_done: RefCell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Spring {
        const NAME: &'static str = "YardSpring";
        type Type = super::Spring;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_layout_manager_type::<gtk::BinLayout>();
        }
    }

    impl ObjectImpl for Spring {
        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for Spring {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let p = self.progress.get();
            if (p - 1.0).abs() < 1e-4 {
                self.parent_snapshot(snapshot);
                return;
            }
            let m = self.motion.get();
            let opacity = (p * 1.7).clamp(0.0, 1.0);
            if opacity <= 0.001 {
                return;
            }
            let dy = (1.0 - p) * m.from_dy;
            snapshot.save();
            snapshot.translate(&Point::new(0.0, dy as f32));
            let clip = (m.from_reveal < 1.0).then(|| self.reveal(m.from_reveal, p));
            if let Some(c) = &clip {
                snapshot.push_rounded_clip(c);
            }
            snapshot.push_opacity(opacity);
            self.parent_snapshot(snapshot);
            snapshot.pop();
            if clip.is_some() {
                snapshot.pop();
            }
            snapshot.restore();
        }
    }

    impl Spring {
        /// The part of the child that shows at progress `p`: the rectangle it
        /// would cover scaled around the origin, so it opens out of the click
        /// point. The shadow comes in as it finishes.
        fn reveal(&self, from: f64, p: f64) -> RoundedRect {
            let obj = self.obj();
            let (w, h) = (obj.width() as f32, obj.height() as f32);
            let (ox, oy) = self.origin.get();
            let (ox, oy) = (ox as f32, oy as f32);
            let s = (from + (1.0 - from) * p).clamp(0.0, 1.0) as f32;
            let k = ((s as f64 - from) / (1.0 - from)).clamp(0.0, 1.0) as f32;
            let pad = SHADOW * k * k;
            let rect = Rect::new(ox - ox * s - pad, oy - oy * s - pad, w * s + 2.0 * pad, h * s + 2.0 * pad);
            RoundedRect::from_rect(rect, RADIUS + pad)
        }
    }
}

glib::wrapper! {
    pub struct Spring(ObjectSubclass<imp::Spring>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for Spring {
    fn default() -> Self {
        glib::Object::new()
    }
}

pub fn animations_enabled() -> bool {
    gtk::Settings::default().map(|s| s.is_gtk_enable_animations()).unwrap_or(true)
}

impl Spring {
    pub fn new(child: &impl IsA<gtk::Widget>, motion: Motion) -> Spring {
        let s = Spring::default();
        child.set_parent(&s);
        s.imp().motion.set(motion);
        s
    }

    pub fn set_origin(&self, x: f64, y: f64) {
        self.imp().origin.set((x, y));
    }

    pub fn set_motion(&self, m: Motion) {
        self.imp().motion.set(m);
    }

    /// Runs the open motion from nothing, optionally after a delay.
    pub fn play_in(&self, delay_ms: u32) {
        let imp = self.imp();
        if !animations_enabled() {
            imp.progress.set(1.0);
            self.queue_draw();
            return;
        }
        imp.closing.set(None);
        imp.progress.set(0.0);
        imp.velocity.set(0.0);
        imp.target.set(1.0);
        imp.last_frame.set(0);
        imp.start_at.set(0);
        imp.delay_us.set(delay_ms as i64 * 1000);
        self.queue_draw();
        self.ensure_ticking();
    }

    /// Runs a quick ease out, then calls `done`.
    pub fn play_out(&self, done: impl Fn() + 'static) {
        let imp = self.imp();
        if !animations_enabled() {
            imp.progress.set(1.0);
            done();
            return;
        }
        *imp.on_done.borrow_mut() = Some(Box::new(done));
        imp.closing.set(Some((0, imp.progress.get())));
        self.ensure_ticking();
        // Without frame callbacks (outputs asleep, surface occluded) the
        // ease never runs; finish anyway so the board always closes.
        let weak = self.downgrade();
        glib::timeout_add_local_once(std::time::Duration::from_millis(400), move || {
            let Some(w) = weak.upgrade() else { return };
            let imp = w.imp();
            let pending = imp.on_done.borrow_mut().take();
            if let Some(done) = pending {
                imp.closing.set(None);
                imp.progress.set(1.0);
                imp.velocity.set(0.0);
                imp.target.set(1.0);
                done();
            }
        });
    }

    pub fn settle(&self) {
        let imp = self.imp();
        imp.progress.set(1.0);
        imp.velocity.set(0.0);
        imp.closing.set(None);
        self.queue_draw();
    }

    fn ensure_ticking(&self) {
        let imp = self.imp();
        if imp.ticking.get() {
            return;
        }
        imp.ticking.set(true);
        self.add_tick_callback(|w, clock| {
            let imp = w.imp();
            let t = clock.frame_time();
            if imp.start_at.get() == 0 {
                imp.start_at.set(t + imp.delay_us.get());
            }
            if let Some((start, from)) = imp.closing.get() {
                let start = if start == 0 {
                    imp.closing.set(Some((t, from)));
                    t
                } else {
                    start
                };
                let k = ((t - start) as f64 / 170_000.0).clamp(0.0, 1.0);
                let eased = k * k;
                imp.progress.set(from * (1.0 - eased));
                w.queue_draw();
                if k >= 1.0 {
                    imp.closing.set(None);
                    imp.ticking.set(false);
                    if let Some(done) = imp.on_done.borrow_mut().take() {
                        done();
                    }
                    return glib::ControlFlow::Break;
                }
                return glib::ControlFlow::Continue;
            }
            if t < imp.start_at.get() {
                imp.last_frame.set(t);
                return glib::ControlFlow::Continue;
            }
            let last = imp.last_frame.get();
            let dt = if last == 0 { 1.0 / 60.0 } else { ((t - last) as f64 / 1e6).clamp(0.0, 0.05) };
            imp.last_frame.set(t);
            let m = imp.motion.get();
            let (mut x, mut v) = (imp.progress.get(), imp.velocity.get());
            // Integrate in small steps so a dropped frame cannot blow up.
            let steps = ((dt / 0.004).ceil() as usize).max(1);
            let h = dt / steps as f64;
            for _ in 0..steps {
                let a = -m.stiffness * (x - imp.target.get()) - m.damping * v;
                v += a * h;
                x += v * h;
            }
            imp.progress.set(x);
            imp.velocity.set(v);
            w.queue_draw();
            if (x - imp.target.get()).abs() < 0.0015 && v.abs() < 0.01 {
                imp.progress.set(imp.target.get());
                imp.ticking.set(false);
                w.queue_draw();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }
}
