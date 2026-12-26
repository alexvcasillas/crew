//! What GPUI has no call for: hiding one window, and a click on Crew in the Dock while windows
//! are open.

use std::cell::Cell;
use std::ffi::{CStr, CString, c_char};
use std::sync::OnceLock;

use block2::RcBlock;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures::channel::oneshot;
use gpui_kit::Window;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::{class, ffi, msg_send, sel};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

/// Kept, so it can be used after GPUI's window is gone.
pub struct NativeWindow(Retained<AnyObject>);

/// Out of sight at once, while Crew is still busy with quitting.
#[cfg(not(test))]
pub fn fade_windows() {
    // SAFETY: the types these methods take, on the main thread, where Crew quits.
    unsafe {
        let app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
        let windows: Retained<AnyObject> = msg_send![&*app, windows];
        let count: usize = msg_send![&*windows, count];
        for ix in 0..count {
            let window: Retained<AnyObject> = msg_send![&*windows, objectAtIndex: ix];
            let () = msg_send![&*window, setAlphaValue: 0f64];
        }
        let () = msg_send![class!(CATransaction), flush];
    }
}

impl NativeWindow {
    pub fn of(window: &Window) -> Option<Self> {
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
            return None;
        };
        let view: *mut AnyObject = handle.ns_view.as_ptr().cast();
        // SAFETY: GPUI's view, alive while `window` is, and this is the main thread.
        unsafe {
            let native: *mut AnyObject = msg_send![view, window];
            Retained::retain(native).map(Self)
        }
    }

    /// Activating the window shows it again.
    pub fn hide(&self) {
        // SAFETY: an NSWindow, and this is the main thread.
        let () = unsafe { msg_send![&*self.0, orderOut: std::ptr::null::<AnyObject>()] };
    }

    /// Resolves when macOS is done taking the window out of full screen. Listens from the call
    /// on, not from the first poll.
    pub fn left_full_screen(&self) -> impl Future<Output = ()> + use<> {
        let (left, leaves) = oneshot::channel();
        let left = Cell::new(Some(left));
        let block = RcBlock::new(move |_: *mut AnyObject| {
            if let Some(left) = left.take() {
                left.send(()).ok();
            }
        });
        let none = std::ptr::null::<AnyObject>();
        // SAFETY: the types these methods take. With no queue the block runs on the main thread,
        // where windows post, and the center keeps its own copy of it.
        let (center, observer) = unsafe {
            let name: Retained<AnyObject> = msg_send![
                class!(NSString),
                stringWithUTF8String: c"NSWindowDidExitFullScreenNotification".as_ptr()
            ];
            let center: Retained<AnyObject> =
                msg_send![class!(NSNotificationCenter), defaultCenter];
            let observer: Retained<AnyObject> = msg_send![
                &*center,
                addObserverForName: &*name,
                object: &*self.0,
                queue: none,
                usingBlock: &*block
            ];
            (center, observer)
        };
        async move {
            leaves.await.ok();
            // SAFETY: what `addObserverForName:` gave.
            let () = unsafe { msg_send![&*center, removeObserver: &*observer] };
        }
    }
}

pub fn ns_string(text: &str) -> Retained<AnyObject> {
    let text = CString::new(text.replace('\0', "")).unwrap_or_default();
    // SAFETY: `text` is UTF-8 and ends with a zero; the string is a copy.
    unsafe { msg_send![class!(NSString), stringWithUTF8String: text.as_ptr()] }
}

pub fn rust_string(text: Option<Retained<AnyObject>>) -> String {
    let Some(text) = text else {
        return String::new();
    };
    // SAFETY: an NSString, which keeps what `UTF8String` gives while it lives.
    unsafe {
        let utf8: *const c_char = msg_send![&*text, UTF8String];
        if utf8.is_null() {
            return String::new();
        }
        CStr::from_ptr(utf8).to_string_lossy().into_owned()
    }
}

pub fn has_app(bundle_id: &str) -> bool {
    // SAFETY: the types these methods take.
    unsafe {
        let workspace: Retained<AnyObject> = msg_send![class!(NSWorkspace), sharedWorkspace];
        let url: Option<Retained<AnyObject>> = msg_send![
            &*workspace,
            URLForApplicationWithBundleIdentifier: &*ns_string(bundle_id)
        ];
        url.is_some()
    }
}

static DOCK_CLICKS: OnceLock<UnboundedSender<()>> = OnceLock::new();

extern "C-unwind" fn reopen(_: *mut AnyObject, _: Sel, _: *mut AnyObject, _: Bool) -> Bool {
    if let Some(clicks) = DOCK_CLICKS.get() {
        clicks.unbounded_send(()).ok();
    }
    Bool::YES
}

/// GPUI only tells of a click while no window shows, so this takes the place of its delegate's
/// method. Call once the app runs.
pub fn dock_clicks() -> Option<UnboundedReceiver<()>> {
    const NAME: &CStr = c"GPUIApplicationDelegate";
    const TYPES: &CStr = c"B@:@B";
    let (clicks, clicked) = unbounded();
    DOCK_CLICKS.set(clicks).ok()?;
    let class: *const AnyClass = AnyClass::get(NAME)?;
    // SAFETY: `reopen` has the signature `TYPES` says, which is the one the method has.
    unsafe {
        let imp: Imp = std::mem::transmute(
            reopen as extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, Bool) -> Bool,
        );
        ffi::class_replaceMethod(
            class.cast_mut(),
            sel!(applicationShouldHandleReopen:hasVisibleWindows:),
            imp,
            TYPES.as_ptr(),
        );
    }
    Some(clicked)
}
