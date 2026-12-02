//! Where the traffic lights (close / minimise / zoom) really are, so the page's
//! toolbar can sit on the same centre line.
//!
//! tao moves the buttons by an inset, but their final position also depends on
//! AppKit's title bar layout (and changes in full screen), so we measure the
//! close button instead of guessing.

use std::ffi::{c_char, c_void};

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct CGPoint { x: f64, y: f64 }
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct CGSize { width: f64, height: f64 }
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct CGRect { origin: CGPoint, size: CGSize }

#[link(name = "objc")]
extern "C" {
    fn sel_registerName(name: *const c_char) -> *mut c_void;
    fn objc_msgSend();
}

/// Distance in points from the top of the window to the centre of the close
/// button, or None if the button isn't there (e.g. hidden in full screen).
///
/// # Safety
/// `ns_window` must be a live NSWindow (tao's `WindowExtMacOS::ns_window`);
/// call on the main thread.
pub unsafe fn traffic_light_center(ns_window: *mut c_void) -> Option<f64> {
    if ns_window.is_null() { return None; }
    // arm64 / x86_64 objc_msgSend, cast per call signature (arm64 needs no _stret).
    let send_id: unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> *mut c_void =
        std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    let send_rect: unsafe extern "C" fn(*mut c_void, *mut c_void) -> CGRect =
        std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    let send_convert: unsafe extern "C" fn(*mut c_void, *mut c_void, CGRect, *mut c_void) -> CGRect =
        std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    let send_bool: unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool =
        std::mem::transmute(objc_msgSend as unsafe extern "C" fn());

    let close = send_id(ns_window, sel_registerName(c"standardWindowButton:".as_ptr()), 0); // NSWindowCloseButton
    if close.is_null() || send_bool(close, sel_registerName(c"isHidden".as_ptr())) { return None; }
    let bounds = send_rect(close, sel_registerName(c"bounds".as_ptr()));
    // toView: nil → window coordinates, origin at the window's bottom-left.
    let in_window = send_convert(close, sel_registerName(c"convertRect:toView:".as_ptr()), bounds, std::ptr::null_mut());
    let frame = send_rect(ns_window, sel_registerName(c"frame".as_ptr()));
    let centre = frame.size.height - (in_window.origin.y + in_window.size.height / 2.0);
    (centre.is_finite() && centre > 0.0 && centre < 200.0).then_some(centre)
}

/// Starts a native window drag from the mouse-down being handled (the page asks
/// for it on its title bar areas only, so drags elsewhere stay the page's).
pub fn drag_from_current_event() {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    // SAFETY: plain AppKit calls on the main thread (wry runs IPC handlers there).
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let event: *mut AnyObject = msg_send![app, currentEvent];
        let window: *mut AnyObject = msg_send![app, keyWindow];
        if !event.is_null() && !window.is_null() {
            let _: () = msg_send![window, performWindowDragWithEvent: event];
        }
    }
}

/// Title bar double-click: what macOS does there (zoom or minimise, per the
/// user's Dock setting).
pub fn title_double_click() {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::NSString;
    // SAFETY: AppKit/Foundation calls on the main thread.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let window: *mut AnyObject = msg_send![app, keyWindow];
        if window.is_null() { return; }
        let defaults: *mut AnyObject = msg_send![class!(NSUserDefaults), standardUserDefaults];
        let key = NSString::from_str("AppleActionOnDoubleClick");
        let action: *mut NSString = msg_send![defaults, stringForKey: &*key];
        let minimise = !action.is_null() && (*action).to_string() == "Minimize";
        if minimise { let _: () = msg_send![window, performMiniaturize: std::ptr::null::<AnyObject>()]; }
        else { let _: () = msg_send![window, performZoom: std::ptr::null::<AnyObject>()]; }
    }
}
