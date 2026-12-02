//! macOS notifications sent by the app itself (UserNotifications), so they carry
//! the Project Hangar icon and name. Outside an app bundle (tests, the CLI) the
//! framework isn't usable: `send` answers false and the caller falls back.

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, AllocAnyThread};
use objc2_foundation::{NSBundle, NSError, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotification, UNNotificationPresentationOptions,
    UNNotificationRequest, UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};
use std::sync::atomic::{AtomicU64, Ordering};

define_class!(
    // Shows our notifications even while the app is in front (the caller decides
    // whether to send one then: see NotifyPrefs::when_focused).
    #[unsafe(super(NSObject))]
    #[name = "HangarNotificationDelegate"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl UNUserNotificationCenterDelegate for Delegate {
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            handler: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            handler.call((UNNotificationPresentationOptions::Banner | UNNotificationPresentationOptions::List,));
        }
    }
);

impl Delegate {
    fn new() -> Retained<Self> {
        let this = Self::alloc().set_ivars(());
        // SAFETY: NSObject's designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

/// Running from an app bundle (the framework needs a bundle identifier).
fn available() -> bool {
    NSBundle::mainBundle().bundleIdentifier().is_some()
}

/// Once at launch: delegate + permission (macOS asks the first time).
pub fn setup() {
    if !available() { return; }
    let center = UNUserNotificationCenter::currentNotificationCenter();
    let delegate = Delegate::new();
    center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    // The center holds it weakly: keep it for the life of the app.
    std::mem::forget(delegate);
    let done = RcBlock::new(|granted: Bool, _err: *mut NSError| {
        if !granted.as_bool() { eprintln!("notifications not allowed (System Settings → Notifications → Project Hangar)"); }
    });
    center.requestAuthorizationWithOptions_completionHandler(
        UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
        &done,
    );
}

/// Posts a notification; false when not running from a bundle.
pub fn send(title: &str, subtitle: &str, body: &str) -> bool {
    if !available() { return false; }
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(title));
    if !subtitle.is_empty() { content.setSubtitle(&NSString::from_str(subtitle)); }
    content.setBody(&NSString::from_str(body));
    let id = NSString::from_str(&format!("hangar-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let request = UNNotificationRequest::requestWithIdentifier_content_trigger(&id, &content, None);
    UNUserNotificationCenter::currentNotificationCenter().addNotificationRequest_withCompletionHandler(&request, None);
    true
}
