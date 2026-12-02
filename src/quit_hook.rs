//! Lets the app veto a system-initiated quit (Dock → Quit, logout, shutdown).
//!
//! Those go through `[NSApp terminate:]`, which asks the app delegate
//! `applicationShouldTerminate:`. tao's delegate (`TaoAppDelegateParent`) doesn't
//! implement it, so macOS would quit right away and the panel could only kill the
//! dev servers on the way out, without asking. We add the method to tao's class at
//! runtime: it answers "cancel" while servers run and lets the app show the same
//! confirmation as closing the window. (tao itself exits with `stop:`, not
//! `terminate:`, so the confirmed quit never comes back through here.)

use std::ffi::{c_char, c_void};
use std::sync::OnceLock;

#[link(name = "objc")]
extern "C" {
    fn objc_getClass(name: *const c_char) -> *mut c_void;
    fn sel_registerName(name: *const c_char) -> *mut c_void;
    fn class_addMethod(cls: *mut c_void, sel: *mut c_void, imp: *const c_void, types: *const c_char) -> bool;
}

const NS_TERMINATE_CANCEL: usize = 0;
const NS_TERMINATE_NOW: usize = 1;

type Hook = Box<dyn Fn() -> bool + Send + Sync>;
static HOOK: OnceLock<Hook> = OnceLock::new();

extern "C" fn should_terminate(_this: *mut c_void, _cmd: *mut c_void, _sender: *mut c_void) -> usize {
    // Never unwind into Objective-C: if the hook panics, let the quit happen.
    let allow = std::panic::catch_unwind(|| HOOK.get().is_none_or(|h| h())).unwrap_or(true);
    if allow { NS_TERMINATE_NOW } else { NS_TERMINATE_CANCEL }
}

/// `allow_quit` runs on the main thread when macOS wants to quit the app; return
/// false to cancel (and ask the user yourself). Call after the tao event loop
/// exists (that is when tao registers its delegate class).
pub fn install(allow_quit: impl Fn() -> bool + Send + Sync + 'static) -> Result<(), &'static str> {
    HOOK.set(Box::new(allow_quit)).map_err(|_| "already installed")?;
    // SAFETY: plain Objective-C runtime calls with NUL-terminated names; the IMP
    // matches the declared type encoding: NSUInteger (Q) for (id self, SEL, id).
    unsafe {
        let cls = objc_getClass(c"TaoAppDelegateParent".as_ptr());
        if cls.is_null() {
            return Err("tao app delegate class not found");
        }
        let sel = sel_registerName(c"applicationShouldTerminate:".as_ptr());
        if !class_addMethod(cls, sel, should_terminate as *const c_void, c"Q@:@".as_ptr()) {
            return Err("tao already implements applicationShouldTerminate:");
        }
    }
    Ok(())
}
