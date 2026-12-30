// let () = msg_send! is a common pattern for objc
#![allow(clippy::let_unit_value)]

use super::window::WindowInner;
use super::{nsstring, nsstring_to_str};
use crate::connection::ConnectionOps;
use crate::macos::from_yes_no;
use crate::os::macos::app::create_app_delegate;
use crate::screen::{ScreenInfo, Screens};
use crate::spawn::*;
use crate::Appearance;
use cocoa::appkit::{
    NSApp, NSApplication, NSApplicationActivationPolicyAccessory,
    NSApplicationActivationPolicyRegular, NSApplicationPresentationOptions, NSScreen,
};
use cocoa::base::{id, nil};
use cocoa::foundation::{NSArray, NSInteger};
use objc::rc::StrongPtr;
use objc::runtime::Object;
use objc::*;
use serde::Deserialize;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::AtomicUsize;

extern "C" {
    fn EnableSecureEventInput() -> i32;
    fn DisableSecureEventInput() -> i32;
}

pub(crate) fn is_main_thread() -> bool {
    unsafe { from_yes_no(msg_send![class!(NSThread), isMainThread]) }
}

// Carbon counts calls across all windows. Only the main thread's
// connection can change this count. The system-wide status also includes
// other applications and cannot tell us whether we hold a reference.
#[derive(Default)]
struct SecureInput {
    held: bool,
    window_id: usize,
    quitting: bool,
}

impl SecureInput {
    fn set(&mut self, window_id: usize, wanted: bool, change: impl FnOnce(bool) -> i32) -> bool {
        let wanted = wanted && !self.quitting;
        if !wanted && self.window_id != window_id {
            // A late notification from a background window must not
            // release the key window's reference.
            return false;
        }
        if self.held != wanted {
            let status = change(wanted);
            if status != 0 {
                log::error!("Failed to set secure event input to {wanted}: OSStatus {status}");
                return self.held;
            }
            self.held = wanted;
        }
        self.window_id = window_id;
        self.held
    }

    fn change(wanted: bool) -> i32 {
        unsafe {
            assert!(is_main_thread());
            if wanted {
                EnableSecureEventInput()
            } else {
                DisableSecureEventInput()
            }
        }
    }
}

#[cfg(test)]
mod secure_input_tests {
    use super::SecureInput;

    #[test]
    fn secure_input_is_counted_once_across_windows() {
        let mut input = SecureInput::default();
        let mut count = 0;
        for (id, wanted, expected) in [
            (1, false, 0),
            (1, true, 1),
            (1, true, 1),
            (2, true, 1),
            (1, false, 1),
            (2, false, 0),
            (2, false, 0),
        ] {
            input.set(id, wanted, |on| {
                count += if on { 1 } else { -1 };
                0
            });
            assert_eq!(count, expected);
        }
    }

    #[test]
    fn secure_input_retries_failed_changes_without_double_counting() {
        let mut input = SecureInput::default();
        assert!(!input.set(1, true, |_| -1));
        assert!(input.set(1, true, |_| 0));
        assert!(input.set(1, false, |_| -1));
        assert!(input.set(1, true, |_| panic!("already held")));
        assert!(!input.set(1, false, |_| 0));
    }

    #[test]
    fn secure_input_stays_off_during_quit() {
        let mut input = SecureInput::default();
        assert!(input.set(1, true, |_| 0));
        input.quitting = true;
        assert!(!input.set(1, true, |on| {
            assert!(!on);
            0
        }));
        assert!(!input.set(2, true, |_| panic!("quitting")));
    }
}

pub struct Connection {
    ns_app: id,
    secure_input: RefCell<SecureInput>,
    pub(crate) windows: RefCell<HashMap<usize, Rc<RefCell<WindowInner>>>>,
    pub(crate) next_window_id: AtomicUsize,
    pub(crate) gl_connection: RefCell<Option<Rc<crate::egl::GlConnection>>>,
    _no_app_nap: StrongPtr,
}

/// Keeps macOS from putting the app in App Nap for as long as the returned
/// activity lives. macOS naps an app when nobody can see its windows, and its
/// threads then run at priority 4. The client of a mux server takes in the
/// output of its panes on the main thread: on a busy machine more arrives than
/// a napping app can handle, and the rest waits in memory.
fn prevent_app_nap() -> StrongPtr {
    // NSActivityOptions in NSProcessInfo.h. Together they are
    // NSActivityUserInteractive, except that an idle system may still sleep.
    // The first alone is not enough: on macOS 26.6 it left a hidden app at
    // priority 28, below the 31 that ordinary programs run at.
    const USER_INITIATED_ALLOWING_IDLE_SYSTEM_SLEEP: u64 = 0x00ef_ffff;
    const LATENCY_CRITICAL: u64 = 0xff_0000_0000;
    unsafe {
        let info: id = msg_send![class!(NSProcessInfo), processInfo];
        StrongPtr::retain(msg_send![info,
            beginActivityWithOptions: USER_INITIATED_ALLOWING_IDLE_SYSTEM_SLEEP | LATENCY_CRITICAL
            reason: *nsstring("Keeping up with the output of mux panes")])
    }
}

impl Connection {
    pub(crate) fn create_new() -> anyhow::Result<Self> {
        // Ensure that the SPAWN_QUEUE is created; it will have nothing
        // to run right now.
        SPAWN_QUEUE.run();

        unsafe {
            let ns_app = NSApp();
            let policy = if crate::connection::start_as_accessory() {
                NSApplicationActivationPolicyAccessory
            } else {
                NSApplicationActivationPolicyRegular
            };
            ns_app.setActivationPolicy_(policy);

            let delegate = create_app_delegate();
            let () = msg_send![ns_app, setDelegate: delegate];

            let conn = Self {
                ns_app,
                secure_input: RefCell::default(),
                windows: RefCell::new(HashMap::new()),
                next_window_id: AtomicUsize::new(1),
                gl_connection: RefCell::new(None),
                _no_app_nap: prevent_app_nap(),
            };
            Ok(conn)
        }
    }

    pub(crate) fn set_secure_input(&self, window_id: usize, wanted: bool) -> (bool, bool) {
        let mut input = self.secure_input.borrow_mut();
        let was_held = input.held;
        let held = input.set(window_id, wanted, SecureInput::change);
        (held, was_held != input.held)
    }

    pub(crate) fn release_secure_input(&self) {
        let id = self.secure_input.borrow().window_id;
        self.set_secure_input(id, false);
    }

    pub fn shutdown_secure_input(&self) {
        self.secure_input.borrow_mut().quitting = true;
        self.release_secure_input();
    }

    pub(crate) fn next_window_id(&self) -> usize {
        self.next_window_id
            .fetch_add(1, ::std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) fn window_by_id(&self, window_id: usize) -> Option<Rc<RefCell<WindowInner>>> {
        self.windows.borrow().get(&window_id).map(Rc::clone)
    }

    pub(crate) fn with_window_inner<
        R,
        F: FnOnce(&mut WindowInner) -> anyhow::Result<R> + Send + 'static,
    >(
        window_id: usize,
        f: F,
    ) -> promise::Future<R>
    where
        R: Send + 'static,
    {
        let mut prom = promise::Promise::new();
        let future = prom.get_future().unwrap();
        promise::spawn::spawn_into_main_thread(async move {
            if let Some(handle) = Connection::get().unwrap().window_by_id(window_id) {
                let mut inner = handle.borrow_mut();
                prom.result(f(&mut inner));
            }
        })
        .detach();

        future
    }
}

/// `/System/Library/CoreServices/SystemVersion.plist`
#[derive(Deserialize, Debug)]
#[serde(rename_all = "PascalCase")]
struct SoftwareVersion {
    product_build_version: String,
    product_user_visible_version: String,
    product_name: String,
}

impl SoftwareVersion {
    fn load() -> anyhow::Result<Self> {
        let vers: Self = plist::from_file("/System/Library/CoreServices/SystemVersion.plist")?;
        Ok(vers)
    }
}

impl ConnectionOps for Connection {
    fn name(&self) -> String {
        if let Ok(vers) = SoftwareVersion::load() {
            format!(
                "{} {} ({})",
                vers.product_name, vers.product_user_visible_version, vers.product_build_version
            )
        } else {
            "macOS".to_string()
        }
    }

    fn default_dpi(&self) -> f64 {
        if let Ok(screens) = self.screens() {
            screens.active.effective_dpi.unwrap_or(crate::DEFAULT_DPI)
        } else {
            crate::DEFAULT_DPI
        }
    }

    fn terminate_message_loop(&self) {
        self.shutdown_secure_input();
        unsafe {
            // bounce via an event callback to encourage stop to apply
            // to the correct level of run loop
            promise::spawn::spawn_into_main_thread(async move {
                let () = msg_send![NSApp(), stop: nil];
                // Generate a UI event so that the run loop breaks out
                // after receiving the stop
                let () = msg_send![NSApp(), abortModal];
            })
            .detach();
        }
    }

    fn get_appearance(&self) -> Appearance {
        let name = unsafe {
            let appearance: id = msg_send![self.ns_app, effectiveAppearance];
            nsstring_to_str(msg_send![appearance, name])
        };
        log::debug!("NSAppearanceName is {name}");
        match name {
            "NSAppearanceNameVibrantDark" | "NSAppearanceNameDarkAqua" => Appearance::Dark,
            "NSAppearanceNameVibrantLight" | "NSAppearanceNameAqua" => Appearance::Light,
            "NSAppearanceNameAccessibilityHighContrastVibrantLight"
            | "NSAppearanceNameAccessibilityHighContrastAqua" => Appearance::LightHighContrast,
            "NSAppearanceNameAccessibilityHighContrastVibrantDark"
            | "NSAppearanceNameAccessibilityHighContrastDarkAqua" => Appearance::DarkHighContrast,
            _ => {
                log::warn!("Unknown NSAppearanceName {name}, assume Light");
                Appearance::Light
            }
        }
    }

    fn run_message_loop(&self) -> anyhow::Result<()> {
        unsafe {
            self.ns_app.run();
        }
        self.shutdown_secure_input();
        self.windows.borrow_mut().clear();
        Ok(())
    }

    fn hide_application(&self) {
        unsafe {
            let () = msg_send![self.ns_app, hide: self.ns_app];
        }
    }

    fn promote_to_regular_application(&self) {
        unsafe {
            self.ns_app
                .setActivationPolicy_(NSApplicationActivationPolicyRegular);
            let any_simple_fullscreen = self
                .windows
                .borrow()
                .values()
                .any(|w| w.borrow().is_simple_fullscreen());
            if any_simple_fullscreen {
                self.ns_app.setPresentationOptions_(
                    NSApplicationPresentationOptions::NSApplicationPresentationAutoHideMenuBar
                        | NSApplicationPresentationOptions::NSApplicationPresentationAutoHideDock,
                );
            }
        }
    }

    fn beep(&self) {
        unsafe {
            NSBeep();
        }
    }

    fn screens(&self) -> anyhow::Result<Screens> {
        let mut by_name = HashMap::new();
        let mut virtual_rect = euclid::rect(0, 0, 0, 0);

        let screens = unsafe { NSScreen::screens(nil) };
        for idx in 0..unsafe { screens.count() } {
            let screen = unsafe { screens.objectAtIndex(idx) };
            let screen = nsscreen_to_screen_info(screen);
            virtual_rect = virtual_rect.union(&screen.rect);
            by_name.insert(screen.name.clone(), screen);
        }

        // The screen with the menu bar is always index 0
        let main = nsscreen_to_screen_info(unsafe { screens.objectAtIndex(0) });

        // The active screen is known as the "main" screen in macOS
        let active = nsscreen_to_screen_info(unsafe { NSScreen::mainScreen(nil) });

        Ok(Screens {
            by_name,
            active,
            main,
            virtual_rect,
        })
    }
}

pub fn nsscreen_to_screen_info(screen: *mut Object) -> ScreenInfo {
    let frame = unsafe { NSScreen::frame(screen) };
    let backing_frame = unsafe { NSScreen::convertRectToBacking_(screen, frame) };
    let rect = euclid::rect(
        backing_frame.origin.x as isize,
        backing_frame.origin.y as isize,
        backing_frame.size.width as isize,
        backing_frame.size.height as isize,
    );
    let has_name =
        from_yes_no(unsafe { msg_send!(screen, respondsToSelector: sel!(localizedName)) });
    let name = if has_name {
        unsafe { nsstring_to_str(msg_send!(screen, localizedName)) }.to_string()
    } else {
        format!(
            "{}x{}@{},{}",
            backing_frame.size.width,
            backing_frame.size.height,
            backing_frame.origin.x,
            backing_frame.origin.y
        )
    };

    let has_max_fps =
        from_yes_no(unsafe { msg_send!(screen, respondsToSelector: sel!(maximumFramesPerSecond)) });
    let max_fps = if has_max_fps {
        let max_fps: NSInteger = unsafe { msg_send!(screen, maximumFramesPerSecond) };
        Some(max_fps as usize)
    } else {
        None
    };

    let scale = backing_frame.size.width / frame.size.width;

    let config = config::configuration();
    let effective_dpi = if let Some(dpi) = config.dpi_by_screen.get(&name).copied() {
        Some(dpi)
    } else if let Some(dpi) = config.dpi {
        Some(dpi)
    } else {
        Some(crate::DEFAULT_DPI * scale)
    };

    ScreenInfo {
        name,
        rect,
        scale,
        max_fps,
        effective_dpi,
    }
}

extern "C" {
    fn NSBeep();
}
