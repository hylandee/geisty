//! The grid view: an `NSView` that hosts the Metal layer, forwards keys and
//! scrolling to its [`Pane`], and draws on a display link that pauses
//! whenever nothing changed (an idle geisty uses no CPU).

use std::cell::{OnceCell, RefCell};
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Instant;

use dispatch2::{DispatchQueue, MainThreadBound};

use geisty_vim::Key;
use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSResponder, NSView};
use objc2_foundation::{NSObject, NSRect, NSRunLoop, NSRunLoopCommonModes, NSSize, NSString};
use objc2_quartz_core::{CADisplayLink, CAFrameRateRange};

use super::atlas::Atlas;
use super::clipboard::Pasteboard;
use super::renderer::Renderer;
use crate::load::LoadEvent;
use crate::pane::{Pane, PaneEffect, SaveDone};
use crate::scene::{FrameInput, Scene};
use crate::theme::Theme;

/// Font size in points.
const FONT_PT: f64 = 13.0;
/// How many times a frame is rebuilt to pick up newly rasterised glyphs.
const GLYPH_PASSES: usize = 3;

/// Timings of the last frame, in milliseconds, shown in the status line.
#[derive(Default)]
struct Timings {
    /// CPU time to build the scene.
    build: f64,
    /// CPU time to upload and encode (includes waiting for a drawable).
    encode: f64,
    /// From the key event to the frame that shows it being committed.
    key_to_commit: Option<f64>,
}

/// Everything the view needs to draw and react to input.
pub(crate) struct State {
    renderer: Renderer,
    atlas: Atlas,
    pane: Pane,
    scene: Scene,
    theme: Theme,
    scale: f64,
    surface: [f64; 2],
    dirty: bool,
    key_at: Option<Instant>,
    timings: Timings,
    status_left: String,
    status_right: String,
}

impl State {
    /// Sets up rendering at `scale` for a pane made by `make_pane(scale,
    /// char_px)`.
    pub(crate) fn new(
        scale: f64,
        make_pane: impl FnOnce(f64, f64) -> Pane,
    ) -> Result<Self, String> {
        let atlas = Atlas::system_mono(FONT_PT * scale);
        let renderer = Renderer::new(&atlas).map_err(|e| format!("Metal setup failed: {e}"))?;
        let pane = make_pane(scale, char_px(&atlas));
        Ok(Self {
            renderer,
            atlas,
            pane,
            scene: Scene::default(),
            theme: Theme::DARK,
            scale,
            surface: [0.0, 0.0],
            dirty: true,
            key_at: None,
            timings: Timings::default(),
            status_left: String::with_capacity(128),
            status_right: String::with_capacity(128),
        })
    }

    /// Re-rasterises glyphs and rescales geometry for a new backing scale.
    fn rescale(&mut self, scale: f64) {
        if (scale - self.scale).abs() < f64::EPSILON {
            return;
        }
        self.atlas = Atlas::system_mono(FONT_PT * scale);
        self.renderer.set_atlas(&self.atlas);
        self.pane.rescale(scale, char_px(&self.atlas));
        self.scale = scale;
        self.dirty = true;
    }

    fn resize(&mut self, surface: [f64; 2]) {
        self.surface = surface;
        self.pane.resize(surface);
        self.dirty = true;
    }

    fn key(&mut self, key: Key) -> PaneEffect {
        self.key_at = Some(Instant::now());
        self.dirty = true;
        self.pane.key(key, &mut Pasteboard)
    }

    fn scroll(&mut self, dx: f64, dy: f64) {
        self.pane.scroll(dx, dy);
        self.dirty = true;
    }

    fn on_load(&mut self, event: LoadEvent) {
        self.pane.on_load(event);
        self.dirty = true;
    }

    fn draw(&mut self) {
        let surface = [to_f32(self.surface[0]), to_f32(self.surface[1])];
        if surface[0] < 1.0 || surface[1] < 1.0 {
            return;
        }
        self.write_status();
        let t0 = Instant::now();
        for _ in 0..GLYPH_PASSES {
            self.scene.build(&FrameInput {
                sheet: &self.pane.shown(),
                layout: &self.pane.layout,
                metrics: &self.pane.metrics,
                viewport: &self.pane.viewport,
                cursor: self.pane.vim.cursor,
                glyphs: &self.atlas.table,
                theme: &self.theme,
                surface,
                status_left: &self.status_left,
                status_right: &self.status_right,
                selection: self.pane.selection(),
                editor: self.pane.editor_view(),
            });
            if self.scene.missing.is_empty() {
                break;
            }
            let change = self.atlas.add(&self.scene.missing);
            self.renderer.update_atlas(&self.atlas, &change);
        }
        let t1 = Instant::now();
        self.renderer
            .render(&self.scene, surface, self.theme.background);
        let t2 = Instant::now();

        self.timings.build = (t1 - t0).as_secs_f64() * 1000.0;
        self.timings.encode = (t2 - t1).as_secs_f64() * 1000.0;
        if let Some(at) = self.key_at.take() {
            self.timings.key_to_commit = Some((t2 - at).as_secs_f64() * 1000.0);
        }
        self.dirty = false;
    }

    fn write_status(&mut self) {
        self.status_left.clear();
        self.pane.status_left(&mut self.status_left);
        self.status_right.clear();
        self.pane.status_right(&mut self.status_right);
        let t = &self.timings;
        let _ = write!(self.status_right, "  ·  build {:.2} ms", t.build);
        if let Some(ms) = t.key_to_commit {
            let _ = write!(self.status_right, "  key {ms:.2} ms");
        }
    }
}

/// The width of one character, in device pixels.
fn char_px(atlas: &Atlas) -> f64 {
    f64::from(atlas.table.get_or_fallback('0').advance)
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "drawable sizes are far below f32 limits"
)]
fn to_f32(v: f64) -> f32 {
    v as f32
}

/// Translates an AppKit key event into a platform-independent key.
/// Returns `None` for keys geisty does not handle (and Cmd shortcuts, which
/// belong to the menu).
fn translate(event: &NSEvent) -> Option<Key> {
    let special = match event.keyCode() {
        53 => Some(Key::Esc),
        36 | 76 => Some(Key::Enter),
        51 => Some(Key::Backspace),
        48 => Some(Key::Tab),
        123 => Some(Key::Left),
        124 => Some(Key::Right),
        125 => Some(Key::Down),
        126 => Some(Key::Up),
        116 => Some(Key::PageUp),
        121 => Some(Key::PageDown),
        _ => None,
    };
    if special.is_some() {
        return special;
    }
    let flags = event.modifierFlags();
    if flags.contains(NSEventModifierFlags::Command) {
        // Cmd-C/X/V reach the view because the menu doesn't claim them.
        let c = event
            .charactersIgnoringModifiers()?
            .to_string()
            .chars()
            .next()?
            .to_ascii_lowercase();
        return matches!(c, 'c' | 'x' | 'v').then_some(Key::Cmd(c));
    }
    if flags.contains(NSEventModifierFlags::Control) {
        let c = event
            .charactersIgnoringModifiers()?
            .to_string()
            .chars()
            .next()?;
        return Some(Key::Ctrl(c.to_ascii_lowercase()));
    }
    let text = event.characters()?.to_string();
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if !c.is_control() => Some(Key::Char(c)),
        _ => None,
    }
}

/// Instance variables of [`GridView`].
#[derive(Default)]
pub(crate) struct ViewIvars {
    state: RefCell<Option<State>>,
    link: OnceCell<Retained<CADisplayLink>>,
}

define_class!(
    // SAFETY: NSView has no subclassing requirements we violate; GridView
    // does not implement Drop.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ViewIvars]
    pub(crate) struct GridView;

    impl GridView {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let Some(key) = translate(event) else {
                return;
            };
            let mut effect = PaneEffect::Redraw;
            self.with_state(|s| effect = s.key(key));
            self.apply(effect);
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            let precise = event.hasPreciseScrollingDeltas();
            let (dx, dy) = (event.scrollingDeltaX(), event.scrollingDeltaY());
            self.with_state(|s| {
                // Precise (trackpad) deltas are points; line deltas are rows.
                let unit = if precise { s.scale } else { s.pane.metrics.row_height };
                s.scroll(-dx * unit, -dy * unit);
            });
            self.request_frame();
        }

        #[unsafe(method(setFrameSize:))]
        #[expect(clippy::multiple_unsafe_ops_per_block, reason = "msg_send! expands to two unsafe operations")]
        fn set_frame_size(&self, size: NSSize) {
            // SAFETY: forwarding the same message to NSView's implementation.
            let () = unsafe { msg_send![super(self), setFrameSize: size] };
            self.layout_layer();
            // Draw synchronously so live resize never shows a stretched frame.
            self.with_state(State::draw);
        }

        #[unsafe(method(viewDidChangeBackingProperties))]
        fn backing_changed(&self) {
            self.layout_layer();
            self.request_frame();
        }

        #[unsafe(method(onDisplayLink:))]
        fn on_display_link(&self, _link: &CADisplayLink) {
            let mut still_dirty = false;
            self.with_state(|s| {
                if s.dirty {
                    s.draw();
                }
                still_dirty = s.dirty;
            });
            if !still_dirty && let Some(link) = self.ivars().link.get() {
                link.setPaused(true);
            }
        }
    }
);

impl GridView {
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "msg_send! expands to two unsafe operations"
    )]
    pub(crate) fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ViewIvars::default());
        // SAFETY: `initWithFrame:` is NSView's designated initialiser.
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    fn with_state(&self, f: impl FnOnce(&mut State)) {
        if let Some(state) = self.ivars().state.borrow_mut().as_mut() {
            f(state);
        }
    }

    /// Applies progress from the background load. Called on the main thread.
    pub(crate) fn on_load(&self, event: LoadEvent) {
        self.with_state(|s| s.on_load(event));
        self.request_frame();
        self.recalc_in_background();
    }

    /// Whether the window may close; if not, says why in the status line.
    pub(crate) fn may_close(&self) -> bool {
        let mut ok = true;
        self.with_state(|s| ok = s.pane.may_close());
        self.request_frame();
        ok
    }

    fn on_saved(&self, done: SaveDone) {
        let mut effect = PaneEffect::Redraw;
        self.with_state(|s| {
            effect = s.pane.on_saved(done);
            s.dirty = true;
        });
        self.apply(effect);
    }

    fn apply(&self, effect: PaneEffect) {
        match effect {
            PaneEffect::Redraw => self.request_frame(),
            PaneEffect::Close => {
                if let Some(window) = self.window() {
                    window.close();
                }
            }
            PaneEffect::Save(job) => {
                self.request_frame();
                self.save_in_background(job);
            }
        }
        self.recalc_in_background();
    }

    /// Recalculates formulas on their own thread, if edits need it, and
    /// takes the values back on the main thread. One runs at a time; edits
    /// made meanwhile are picked up by the next.
    fn recalc_in_background(&self) {
        let mut job = None;
        self.with_state(|s| job = s.pane.take_recalc());
        let Some(job) = job else { return };
        let mtm = self.mtm();
        let view = Arc::new(MainThreadBound::new(self.retain(), mtm));
        let spawned = std::thread::Builder::new()
            .name("geisty-calc".to_owned())
            .spawn(move || {
                let done = job.run();
                DispatchQueue::main().exec_async(move || {
                    let mtm =
                        MainThreadMarker::new().expect("the main queue runs on the main thread");
                    view.get(mtm).on_recalc(done);
                });
            });
        if spawned.is_err() {
            // Out of threads: values stay as they were until the next edit.
            self.with_state(|s| s.pane.recalc_failed());
        }
    }

    fn on_recalc(&self, done: geisty_core::doc::RecalcDone) {
        let mut effect = PaneEffect::Redraw;
        self.with_state(|s| {
            effect = s.pane.recalc_done(done);
            s.dirty = true;
        });
        self.apply(effect);
    }

    /// Writes the file on its own thread, so a big save never stalls
    /// typing, and reports back on the main thread.
    fn save_in_background(&self, job: Box<crate::pane::SaveJob>) {
        let mtm = self.mtm();
        let view = Arc::new(MainThreadBound::new(self.retain(), mtm));
        let spawned = std::thread::Builder::new()
            .name("geisty-save".to_owned())
            .spawn(move || {
                let done = job.run();
                DispatchQueue::main().exec_async(move || {
                    let mtm =
                        MainThreadMarker::new().expect("the main queue runs on the main thread");
                    view.get(mtm).on_saved(done);
                });
            });
        if let Err(e) = spawned {
            self.with_state(|s| s.pane.save_failed(&e));
            self.request_frame();
        }
    }

    /// Unpauses the display link; it pauses itself again once idle.
    fn request_frame(&self) {
        if let Some(link) = self.ivars().link.get() {
            link.setPaused(false);
        }
    }

    /// Installs the renderer's layer, titles the window and starts the
    /// display link.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "sel! is an unsafe operation inside the call"
    )]
    pub(crate) fn attach(&self, state: State) {
        let layer = state.renderer.layer();
        // Layer-hosting view: set the layer first, then ask for layer backing.
        self.setLayer(Some(layer));
        self.setWantsLayer(true);
        if let Some(window) = self.window() {
            window.setTitle(&NSString::from_str(state.pane.name()));
        }
        *self.ivars().state.borrow_mut() = Some(state);
        self.layout_layer();

        // SAFETY: `self` responds to `onDisplayLink:` taking a CADisplayLink.
        let link = unsafe { self.displayLinkWithTarget_selector(self, sel!(onDisplayLink:)) };
        link.setPreferredFrameRateRange(CAFrameRateRange {
            minimum: 60.0,
            maximum: 120.0,
            preferred: 120.0,
        });
        // SAFETY: NSRunLoopCommonModes is a valid run loop mode constant.
        unsafe { link.addToRunLoop_forMode(&NSRunLoop::mainRunLoop(), NSRunLoopCommonModes) };
        let _ = self.ivars().link.set(link);
        self.request_frame();
    }

    /// Matches the Metal layer's frame, scale and drawable size to the view.
    fn layout_layer(&self) {
        let bounds = self.bounds();
        let scale = self.window().map_or(1.0, |w| w.backingScaleFactor());
        self.with_state(|s| {
            s.rescale(scale);
            let layer = s.renderer.layer();
            layer.setFrame(bounds);
            layer.setContentsScale(scale);
            let px = NSSize::new(
                (bounds.size.width * scale).round(),
                (bounds.size.height * scale).round(),
            );
            layer.setDrawableSize(px);
            s.resize([px.width, px.height]);
        });
    }
}
