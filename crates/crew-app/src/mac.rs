//! What GPUI has no call for: hiding one window, and a click on Crew in the Dock while windows
//! are open.

use std::ffi::CStr;
use std::sync::OnceLock;

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use gpui_kit::Window;
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::{ffi, msg_send, sel};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

/// Activating the window shows it again.
pub fn hide_window(window: &Window) {
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return;
    };
    // SAFETY: GPUI's view, alive while `window` is, and this is the main thread.
    unsafe {
        let view: *mut AnyObject = handle.ns_view.as_ptr().cast();
        let native: *mut AnyObject = msg_send![view, window];
        if !native.is_null() {
            let () = msg_send![native, orderOut: std::ptr::null::<AnyObject>()];
        }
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
