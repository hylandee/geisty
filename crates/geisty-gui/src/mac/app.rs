//! The AppKit application: start-up, the menu, and one window per sheet.
//! Loading runs on a background thread and reports back to the window's view
//! through the main dispatch queue.

use std::cell::{OnceCell, RefCell};
use std::sync::Arc;

use dispatch2::{DispatchQueue, MainThreadBound};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationTerminateReply, NSBackingStoreType, NSMenu, NSMenuItem, NSWindow,
    NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{
    NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, ns_string,
};

use super::view::{GridView, State};
use crate::load::{Source, load, undo_dir};
use crate::pane::Pane;

/// Instance variables of [`AppDelegate`].
#[derive(Default)]
struct DelegateIvars {
    window: OnceCell<Retained<NSWindow>>,
    view: OnceCell<Retained<GridView>>,
    source: RefCell<Option<Source>>,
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

        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _app: &NSApplication) -> NSApplicationTerminateReply {
            if self.may_close() {
                NSApplicationTerminateReply::TerminateNow
            } else {
                NSApplicationTerminateReply::TerminateCancel
            }
        }
    }

    unsafe impl NSWindowDelegate for AppDelegate {
        #[unsafe(method(windowShouldClose:))]
        fn window_should_close(&self, _window: &NSWindow) -> bool {
            self.may_close()
        }
    }
);

impl AppDelegate {
    fn new(mtm: MainThreadMarker, source: Source) -> Retained<Self> {
        let ivars = DelegateIvars {
            source: RefCell::new(Some(source)),
            ..DelegateIvars::default()
        };
        let this = Self::alloc(mtm).set_ivars(ivars);
        // SAFETY: `init` is NSObject's designated initialiser.
        unsafe { msg_send![super(this), init] }
    }

    /// Whether the window may close: not with unsaved changes, which must
    /// be written or discarded with `:q!` first.
    fn may_close(&self) -> bool {
        self.ivars().view.get().is_none_or(|view| view.may_close())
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
        window.center();

        let source = self.ivars().source.take().unwrap_or(Source::New);
        let view = GridView::new(mtm, frame);
        window.setContentView(Some(&view));
        window.makeFirstResponder(Some(&view));
        let name = source.name();
        let state = State::new(window.backingScaleFactor(), |scale, char_px| {
            match &source {
                Source::New => Pane::untitled(scale, char_px),
                Source::File(path) => Pane::loading(name, Some(path.clone()), scale, char_px),
                Source::Stdin => Pane::loading(name, None, scale, char_px),
            }
            .with_undo_dir(undo_dir())
        })?;
        view.attach(state);
        if source != Source::New {
            start_loading(source, &view, mtm)?;
        }

        window.setDelegate(Some(ProtocolObject::from_ref(self)));
        window.makeKeyAndOrderFront(None);
        NSApplication::sharedApplication(mtm).activate();
        let _ = self.ivars().window.set(window);
        let _ = self.ivars().view.set(view);
        Ok(())
    }
}

/// Loads `source` on a background thread, sending each event to `view` on
/// the main thread.
fn start_loading(
    source: Source,
    view: &Retained<GridView>,
    mtm: MainThreadMarker,
) -> Result<(), String> {
    let view = Arc::new(MainThreadBound::new(Retained::clone(view), mtm));
    std::thread::Builder::new()
        .name("geisty-load".to_owned())
        .spawn(move || {
            load(&source, undo_dir().as_deref(), |event| {
                let view = Arc::clone(&view);
                DispatchQueue::main().exec_async(move || {
                    let mtm =
                        MainThreadMarker::new().expect("the main queue runs on the main thread");
                    view.get(mtm).on_load(event);
                });
            });
        })
        .map(drop)
        .map_err(|e| format!("could not start loading: {e}"))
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

/// Shows `source` in a window and runs the app until the user quits. Must be
/// called on the main thread.
pub fn run(source: Source) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("geisty must be started on the main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    let delegate = AppDelegate::new(mtm, source);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.setMainMenu(Some(&main_menu(mtm)));
    app.run();
    Ok(())
}
