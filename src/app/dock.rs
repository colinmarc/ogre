#[cfg(target_os = "macos")]
pub fn set_icon() {
    use objc2::{AllocAnyThread as _, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;

    let Some(main_thread) = MainThreadMarker::new() else {
        return;
    };
    let data = NSData::with_bytes(include_bytes!("../../assets/ogre.png"));
    let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) else {
        return;
    };
    let app = NSApplication::sharedApplication(main_thread);
    unsafe { app.setApplicationIconImage(Some(&image)) };
}

#[cfg(not(target_os = "macos"))]
pub fn set_icon() {}

/// Outside an app bundle, the Dock and the menu bar label the app with the
/// executable's file name, "ogre". LaunchServices has no public way to change
/// that for a running process, so this uses the same private call as the JDK's
/// `-Xdock:name`.
#[cfg(target_os = "macos")]
pub fn set_name() {
    use std::ffi::c_void;

    use objc2_foundation::NSString;

    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        static _kLSDisplayNameKey: *const c_void;
        fn _LSGetCurrentApplicationASN() -> *const c_void;
        fn _LSSetApplicationInformationItem(
            session: i32,
            asn: *const c_void,
            key: *const c_void,
            value: *const c_void,
            info: *mut *const c_void,
        ) -> i32;
    }
    const DEFAULT_SESSION: i32 = -2;

    let name = NSString::from_str("Ogre");
    let status = unsafe {
        _LSSetApplicationInformationItem(
            DEFAULT_SESSION,
            _LSGetCurrentApplicationASN(),
            _kLSDisplayNameKey,
            (&*name as *const NSString).cast(),
            std::ptr::null_mut(),
        )
    };
    if status != 0 {
        log::warn!("setting the dock name failed: {status}");
    }
}

#[cfg(not(target_os = "macos"))]
pub fn set_name() {}
