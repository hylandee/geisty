//! The AppKit application: one window whose content view hosts the Metal
//! layer, receives keys and scroll events, and draws on a display link that
//! pauses whenever nothing changed (an idle geisty uses no CPU).

use std::cell::{OnceCell, RefCell};
use std::fmt::Write as _;
use std::time::Instant;

use geisty_core::{CellSource, ColumnLayout, GridMetrics, SyntheticSheet, Viewport};
use geisty_vim::{Key, MotionContext, Vim};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSBackingStoreType,
    NSEvent, NSEventModifierFlags, NSMenu, NSMenuItem, NSResponder, NSView, NSWindow,
    NSWindowStyleMask,
};
use objc2_foundation::{
    NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes,
    NSSize, ns_string,
};
use objc2_quartz_core::{CADisplayLink, CAFrameRateRange};

use super::atlas::Atlas;
use super::renderer::Renderer;
use crate::glyphs::GlyphTable;
use crate::scene::{FrameInput, Scene, cell_area};
use crate::theme::Theme;

const FONT_PT: f64 = 13.0;
const COLUMN_PT: f64 = 110.0;
const ROWS: u32 = 10_000_000;
const COLS: u32 = 50;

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
struct State {
    renderer: Renderer,
    glyphs: GlyphTable,
    sheet: SyntheticSheet,
    layout: ColumnLayout,
    metrics: GridMetrics,
    viewport: Viewport,
    vim: Vim,
    scene: Scene,
    theme: Theme,
    scale: f64,
    surface: [f64; 2],
    dirty: bool,
    key_at: Option<Instant>,
    timings: Timings,
    status: String,
}

impl State {
    fn new(scale: f64) -> Result<Self, String> {
        let atlas = Atlas::system_mono(FONT_PT * scale);
        let renderer = Renderer::new(&atlas).map_err(|e| format!("Metal setup failed: {e}"))?;
        Ok(Self {
            renderer,
            glyphs: atlas.table,
            sheet: SyntheticSheet::new(ROWS, COLS),
            layout: ColumnLayout::uniform(COLS, (COLUMN_PT * scale).round()),
            metrics: GridMetrics::scaled(scale),
            viewport: Viewport::default(),
            vim: Vim::default(),
            scene: Scene::default(),
            theme: Theme::DARK,
            scale,
            surface: [0.0, 0.0],
            dirty: true,
            key_at: None,
            timings: Timings::default(),
            status: String::with_capacity(128),
        })
    }

    /// Re-rasterises glyphs and rescales geometry for a new backing scale.
    fn rescale(&mut self, scale: f64) {
        if (scale - self.scale).abs() < f64::EPSILON {
            return;
        }
        let atlas = Atlas::system_mono(FONT_PT * scale);
        self.renderer.set_atlas(&atlas);
        self.glyphs = atlas.table;
        let ratio = scale / self.scale;
        self.viewport.scroll_x *= ratio;
        self.viewport.scroll_y *= ratio;
        self.layout = ColumnLayout::uniform(COLS, (COLUMN_PT * scale).round());
        self.metrics = GridMetrics::scaled(scale);
        self.scale = scale;
        self.dirty = true;
    }

    fn resize(&mut self, surface: [f64; 2]) {
        self.surface = surface;
        let [w, h] = cell_area(&self.metrics, surface);
        self.viewport.width = w;
        self.viewport.height = h;
        // Re-clamp the scroll position to the new size.
        self.viewport
            .scroll_by(0.0, 0.0, &self.metrics, &self.layout, self.sheet.size());
        self.dirty = true;
    }

    fn key(&mut self, key: Key) {
        let ctx = MotionContext {
            size: self.sheet.size(),
            page_rows: self.viewport.page_rows(&self.metrics),
        };
        self.vim.handle(key, ctx);
        self.viewport
            .reveal(self.vim.cursor, &self.metrics, &self.layout);
        self.key_at = Some(Instant::now());
        self.dirty = true;
    }

    fn scroll(&mut self, dx: f64, dy: f64) {
        self.viewport
            .scroll_by(dx, dy, &self.metrics, &self.layout, self.sheet.size());
        self.dirty = true;
    }

    fn draw(&mut self) {
        let surface = [to_f32(self.surface[0]), to_f32(self.surface[1])];
        if surface[0] < 1.0 || surface[1] < 1.0 {
            return;
        }
        self.status.clear();
        write!(
            self.status,
            "build {:.2} ms  encode {:.2} ms",
            self.timings.build, self.timings.encode
        )
        .expect("writing to a String cannot fail");
        if let Some(ms) = self.timings.key_to_commit {
            write!(self.status, "  key {ms:.2} ms").expect("writing to a String cannot fail");
        }

        let t0 = Instant::now();
        self.scene.build(&FrameInput {
            sheet: &self.sheet,
            layout: &self.layout,
            metrics: &self.metrics,
            viewport: &self.viewport,
            cursor: self.vim.cursor,
            glyphs: &self.glyphs,
            theme: &self.theme,
            surface,
            status_right: &self.status,
        });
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
        return None;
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
struct ViewIvars {
    state: RefCell<Option<State>>,
    link: OnceCell<Retained<CADisplayLink>>,
}

define_class!(
    // SAFETY: NSView has no subclassing requirements we violate; GridView
    // does not implement Drop.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ViewIvars]
    struct GridView;

    impl GridView {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if let Some(key) = translate(event) {
                self.with_state(|s| s.key(key));
                self.request_frame();
            }
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            let precise = event.hasPreciseScrollingDeltas();
            let (dx, dy) = (event.scrollingDeltaX(), event.scrollingDeltaY());
            self.with_state(|s| {
                // Precise (trackpad) deltas are points; line deltas are rows.
                let unit = if precise { s.scale } else { s.metrics.row_height };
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
    fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ViewIvars::default());
        // SAFETY: `initWithFrame:` is NSView's designated initialiser.
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    fn with_state(&self, f: impl FnOnce(&mut State)) {
        if let Some(state) = self.ivars().state.borrow_mut().as_mut() {
            f(state);
        }
    }

    /// Unpauses the display link; it pauses itself again once idle.
    fn request_frame(&self) {
        if let Some(link) = self.ivars().link.get() {
            link.setPaused(false);
        }
    }

    /// Installs the renderer's layer and starts the display link.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "sel! is an unsafe operation inside the call"
    )]
    fn attach(&self, state: State) {
        let layer = state.renderer.layer();
        // Layer-hosting view: set the layer first, then ask for layer backing.
        self.setLayer(Some(layer));
        self.setWantsLayer(true);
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

/// Instance variables of [`AppDelegate`].
#[derive(Default)]
struct DelegateIvars {
    window: OnceCell<Retained<NSWindow>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = DelegateIvars]
    struct AppDelegate;

    unsafe impl NSObjectProtocol for AppDelegate {}

    unsafe impl NSApplicationDelegate for AppDelegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _notification: &NSNotification) {
            let mtm = self.mtm();
            if let Err(message) = self.open_window(mtm) {
                report_fatal(&message);
                NSApplication::sharedApplication(mtm).terminate(None);
            }
        }

        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn should_terminate_after_last_window_closed(&self, _app: &NSApplication) -> bool {
            true
        }
    }
);

impl AppDelegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DelegateIvars::default());
        // SAFETY: `init` is NSObject's designated initialiser.
        unsafe { msg_send![super(this), init] }
    }

    fn open_window(&self, mtm: MainThreadMarker) -> Result<(), String> {
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1280.0, 800.0));
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable;
        // SAFETY: standard window initialiser with a valid frame and style.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: we keep our own strong reference, so AppKit must not release it.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(ns_string!("geisty"));
        window.center();

        let view = GridView::new(mtm, frame);
        window.setContentView(Some(&view));
        window.makeFirstResponder(Some(&view));
        let state = State::new(window.backingScaleFactor())?;
        view.attach(state);

        window.makeKeyAndOrderFront(None);
        NSApplication::sharedApplication(mtm).activate();
        let _ = self.ivars().window.set(window);
        Ok(())
    }
}

#[expect(
    clippy::print_stderr,
    reason = "fatal start-up errors have nowhere else to go yet"
)]
fn report_fatal(message: &str) {
    eprintln!("geisty: {message}");
}

#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "sel! is an unsafe operation inside the call"
)]
fn main_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let menu = NSMenu::new(mtm);
    let app_item = NSMenuItem::new(mtm);
    let app_menu = NSMenu::new(mtm);
    // SAFETY: `terminate:` is an NSApplication action taking a sender.
    let quit = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Quit geisty"),
            Some(sel!(terminate:)),
            ns_string!("q"),
        )
    };
    app_menu.addItem(&quit);
    app_item.setSubmenu(Some(&app_menu));
    menu.addItem(&app_item);
    menu
}

/// Runs the app until the user quits. Must be called on the main thread.
pub fn run() -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("geisty must be started on the main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    let delegate = AppDelegate::new(mtm);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.setMainMenu(Some(&main_menu(mtm)));
    app.run();
    Ok(())
}
