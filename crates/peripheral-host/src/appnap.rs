//! macOS App Nap / timer-coalescing opt-out.
//!
//! macOS suspends or coalesces timers for an app that is backgrounded,
//! occluded or idle ("App Nap"). Short `thread::sleep` calls then overshoot by
//! tens of milliseconds, which is what made the K95 brightness re-send — twelve
//! reports at ~1 ms each — take ~500 ms a few minutes after the window lost
//! focus. The pacing itself was correct; the OS was throttling the timer used
//! to pay it.
//!
//! The root fix is to ask `NSProcessInfo` for one latency-critical activity at
//! startup and hold the returned token for the whole process lifetime:
//!
//! ```objc
//! [[NSProcessInfo processInfo]
//!     beginActivityWithOptions:(NSActivityUserInitiatedAllowingIdleSystemSleep
//!                                | NSActivityLatencyCritical)
//!                       reason:@"…"];
//! ```
//!
//! `NSActivityUserInitiatedAllowingIdleSystemSleep`, not plain
//! `NSActivityUserInitiated`: the plain variant also sets
//! `NSActivityIdleSystemSleepDisabled`, which would pin the machine awake for
//! as long as the app runs. Timers only need the latency-critical bit.
//!
//! The Objective-C runtime is called through `objc_msgSend` declared here, so
//! no new crate dependency is added. Other platforms have no App Nap and every
//! entry point is a no-op.

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::{CStr, c_char, c_void};
    #[cfg(test)]
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

    // NSProcessInfo.h, `NSActivityOptions` (macOS 10.9+):
    //   NSActivityIdleSystemSleepDisabled          = 1ULL << 20
    //   NSActivityUserInitiated                    = 0x00FFFFFFULL
    //                                             |= IdleSystemSleepDisabled
    //   NSActivityUserInitiatedAllowingIdleSystemSleep
    //                                              = 0x00FFFFFF & ~(1 << 20)
    //                                              = 0x00EFFFFFULL
    //   NSActivityLatencyCritical                  = 0xFF00000000ULL
    //
    // The allowing-idle-sleep variant is deliberate: plain
    // `NSActivityUserInitiated` also sets `NSActivityIdleSystemSleepDisabled`,
    // which shows up in `pmset -g assertions` as `PreventUserIdleSystemSleep`
    // and keeps the whole machine awake while the app is open. Only the
    // latency-critical bit is wanted here.
    const NS_ACTIVITY_USER_INITIATED_ALLOWING_IDLE_SLEEP: u64 = 0x00EF_FFFF;
    const NS_ACTIVITY_LATENCY_CRITICAL: u64 = 0xFF_0000_0000;

    type Id = *mut c_void;
    type Sel = *mut c_void;

    /// The `id<NSObject>` token returned by `beginActivityWithOptions:reason:`.
    /// Kept in a static so the activity is never ended: that is the point.
    static ACTIVITY: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
    /// Guards the one-shot: the startup call must create exactly one activity.
    static REQUESTED: AtomicBool = AtomicBool::new(false);
    /// Test-only proof that the runtime call happened once, not just the gate.
    #[cfg(test)]
    static REQUESTS: AtomicUsize = AtomicUsize::new(0);

    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Sel;
        /// The one message-send ABI entry point; each call site casts it to the
        /// selector's shape below. On arm64 no `stret` variant is involved
        /// because every return here is a pointer.
        fn objc_msgSend();
    }

    // NSProcessInfo is Foundation, not libobjc: linking the framework loads the
    // image whose classes `objc_getClass` looks up below.
    #[link(name = "Foundation", kind = "framework")]
    unsafe extern "C" {}

    type Send0 = unsafe extern "C" fn(Id, Sel) -> Id;
    type Send1Char = unsafe extern "C" fn(Id, Sel, *const c_char) -> Id;
    type Send2Word = unsafe extern "C" fn(Id, Sel, u64, Id) -> Id;

    fn msg_send_ptr() -> *const () {
        objc_msgSend as *const ()
    }

    unsafe fn send0(receiver: Id, selector: Sel) -> Id {
        let send: Send0 = unsafe { std::mem::transmute::<*const (), _>(msg_send_ptr()) };
        unsafe { send(receiver, selector) }
    }

    unsafe fn send1_char(receiver: Id, selector: Sel, argument: *const c_char) -> Id {
        let send: Send1Char = unsafe { std::mem::transmute::<*const (), _>(msg_send_ptr()) };
        unsafe { send(receiver, selector, argument) }
    }

    unsafe fn send2_word(receiver: Id, selector: Sel, word: u64, object: Id) -> Id {
        let send: Send2Word = unsafe { std::mem::transmute::<*const (), _>(msg_send_ptr()) };
        unsafe { send(receiver, selector, word, object) }
    }

    fn selector(name: &CStr) -> Sel {
        unsafe { sel_registerName(name.as_ptr()) }
    }

    /// `[[NSProcessInfo processInfo] beginActivityWithOptions:… reason:@"…"]`,
    /// returning a retained token (or null if the runtime call failed).
    ///
    /// The reason `NSString` is built with `alloc`/`initWithUTF8String:` rather
    /// than a convenience constructor, so it does not depend on an autorelease
    /// pool existing before the window is up. Both small objects live for the
    /// process, matching the activity token.
    unsafe fn begin_latency_critical_activity() -> Id {
        let process_info_class = unsafe { objc_getClass(c"NSProcessInfo".as_ptr()) };
        let string_class = unsafe { objc_getClass(c"NSString".as_ptr()) };
        if process_info_class.is_null() || string_class.is_null() {
            return std::ptr::null_mut();
        }

        let reason_alloc = unsafe { send0(string_class, selector(c"alloc")) };
        let reason = unsafe {
            send1_char(
                reason_alloc,
                selector(c"initWithUTF8String:"),
                c"Peripheral Configurator: keep K95 brightness writes on time".as_ptr(),
            )
        };
        let process_info = unsafe { send0(process_info_class, selector(c"processInfo")) };
        let options = NS_ACTIVITY_USER_INITIATED_ALLOWING_IDLE_SLEEP | NS_ACTIVITY_LATENCY_CRITICAL;
        let activity = unsafe {
            send2_word(
                process_info,
                selector(c"beginActivityWithOptions:reason:"),
                options,
                reason,
            )
        };
        if activity.is_null() {
            return activity;
        }
        // The method returns +0 under manual retain/release; retain it so the
        // caller's pool cannot end the activity behind our back.
        unsafe { send0(activity, selector(c"retain")) }
    }

    /// Request the activity once; later calls are no-ops that return `false`.
    pub fn opt_out() -> bool {
        if REQUESTED.swap(true, Ordering::SeqCst) {
            return false;
        }
        #[cfg(test)]
        REQUESTS.fetch_add(1, Ordering::SeqCst);
        let activity = unsafe { begin_latency_critical_activity() };
        if activity.is_null() {
            // Do not spend the one-shot on a failed runtime call: a later
            // command may retry once, and the caller can surface the failure.
            REQUESTED.store(false, Ordering::SeqCst);
            return false;
        }
        ACTIVITY.store(activity, Ordering::SeqCst);
        true
    }

    pub fn is_opted_out() -> bool {
        !ACTIVITY.load(Ordering::SeqCst).is_null()
    }

    #[cfg(test)]
    pub fn request_count() -> usize {
        REQUESTS.load(Ordering::SeqCst)
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    pub fn opt_out() -> bool {
        false
    }

    pub fn is_opted_out() -> bool {
        false
    }

    #[cfg(test)]
    pub fn request_count() -> usize {
        0
    }
}

/// Opt this process out of App Nap for its lifetime.
///
/// Call once on the startup path, before the window and the device worker.
/// Idempotent: only the first call requests the activity. Returns whether this
/// call created it; it is always `false` (and a no-op) off macOS.
pub fn opt_out_of_app_nap() -> bool {
    imp::opt_out()
}

/// Whether the process still holds the latency-critical activity token.
///
/// Always `false` off macOS, where there is nothing to hold.
pub fn is_opted_out() -> bool {
    imp::is_opted_out()
}

#[cfg(test)]
fn request_count() -> usize {
    imp::request_count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_nap_opt_out_is_requested_once() {
        // First call is the startup call, second is any later caller.
        let first = opt_out_of_app_nap();
        let second = opt_out_of_app_nap();

        if cfg!(target_os = "macos") {
            assert!(
                first,
                "startup must request one latency-critical user-initiated activity"
            );
            assert!(
                !second,
                "a second call must not stack another activity on the process"
            );
            assert!(
                is_opted_out(),
                "the activity token must stay alive for the process lifetime"
            );
        } else {
            assert!(!first, "App Nap does not exist here: the helper must no-op");
            assert!(
                !second,
                "App Nap does not exist here: the helper must no-op"
            );
            assert!(!is_opted_out(), "no token can be held off macOS");
        }

        let expected_requests = if cfg!(target_os = "macos") { 1 } else { 0 };
        assert_eq!(
            request_count(),
            expected_requests,
            "the Objective-C call must run once on macOS and never off macOS"
        );
    }
}
