//! Keep local event bookkeeping independent of the focused pane. AppKit may
//! consume a key for a menu equivalent or an input method before keyDown:.
use block2::RcBlock;
use cocoa::appkit::{
    NSApp, NSEvent, NSEventMask as Mask, NSEventModifierFlags as Flags, NSEventType::*,
};
use cocoa::base::{id, nil};
use objc::rc::StrongPtr;
use objc::{class, msg_send, sel, sel_impl};
use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

#[link(name = "AppKit", kind = "framework")]
extern "C" {
    static NSApplicationDidResignActiveNotification: id;
}

const MODIFIERS: Flags = Flags::from_bits_truncate(
    Flags::NSShiftKeyMask.bits()
        | Flags::NSControlKeyMask.bits()
        | Flags::NSAlternateKeyMask.bits()
        | Flags::NSCommandKeyMask.bits(),
);

#[derive(Default)]
struct Presses {
    keys: BTreeSet<u16>,
    buttons: BTreeSet<isize>,
    modifiers: bool,
    revision: u64,
    resignations: u64,
}

impl Presses {
    fn key(&mut self, code: u16, down: bool) {
        if down {
            self.keys.insert(code);
        } else {
            self.keys.remove(&code);
        }
    }
    fn button(&mut self, code: isize, down: bool) {
        if down {
            self.buttons.insert(code);
        } else {
            self.buttons.remove(&code);
        }
    }
    fn idle(&self) -> bool {
        self.keys.is_empty() && self.buttons.is_empty() && !self.modifiers
    }
    fn clear(&mut self) {
        if !self.idle() {
            self.keys.clear();
            self.buttons.clear();
            self.modifiers = false;
            self.revision = self.revision.wrapping_add(1);
        }
    }
    fn sync_resignations(&mut self, latest: u64) {
        if self.resignations != latest {
            self.resignations = latest;
            self.clear();
        }
    }
    fn idle_revision(&self) -> Result<u64, &'static str> {
        if self.idle() {
            return Ok(self.revision);
        }
        if !self.keys.is_empty() {
            return Err("waiting for a key release");
        }
        if !self.buttons.is_empty() {
            return Err("waiting for a mouse release");
        }
        Err("waiting for modifier release")
    }
    fn observe(&mut self, latest_resignations: u64, event: id) -> (u64, &'static str) {
        self.sync_resignations(latest_resignations);
        self.revision = self.revision.wrapping_add(1);
        let kind = unsafe {
            let event_type = event.eventType();
            // Ignore modifierFlags on pointer and scroll events because background
            // scroll, Command-click and trailing pointer events arrive without
            // NSFlagsChanged, and skip drags so trailing drags cannot re-press buttons.
            match event_type {
                NSFlagsChanged => {
                    self.modifiers = event.modifierFlags().intersects(MODIFIERS);
                    "modifiers"
                }
                NSKeyDown => {
                    self.modifiers = event.modifierFlags().intersects(MODIFIERS);
                    self.key(event.keyCode(), true);
                    if event.isARepeat() {
                        "repeat"
                    } else {
                        "down"
                    }
                }
                NSKeyUp => {
                    self.modifiers &= event.modifierFlags().intersects(MODIFIERS);
                    self.key(event.keyCode(), false);
                    "up"
                }
                NSLeftMouseDown | NSRightMouseDown | NSOtherMouseDown => {
                    self.button(event.buttonNumber() as isize, true);
                    "press"
                }
                NSLeftMouseDragged | NSRightMouseDragged | NSOtherMouseDragged => "drag",
                NSLeftMouseUp | NSRightMouseUp | NSOtherMouseUp => {
                    self.button(event.buttonNumber() as isize, false);
                    "release"
                }
                NSScrollWheel => "scroll",
                _ => "modifiers",
            }
        };
        (self.revision, kind)
    }
}

thread_local! {
    static DEPTH:Cell<usize>=const {Cell::new(0)};
}

/// Nested interpretKeyEvents: callbacks can clear marked text before the final
/// committed key is dispatched. An observation is valid only outside the call.
pub(super) struct Dispatch;
impl Dispatch {
    pub fn enter() -> Self {
        DEPTH.with(|d| d.set(d.get() + 1));
        Self
    }
}
impl Drop for Dispatch {
    fn drop(&mut self) {
        DEPTH.with(|d| d.set(d.get() - 1));
    }
}

struct FocusObserver {
    center: StrongPtr,
    token: StrongPtr,
}

impl FocusObserver {
    fn new(center: id, sender: id, resignations: Arc<AtomicU64>) -> anyhow::Result<Self> {
        anyhow::ensure!(
            center != nil && sender != nil,
            "application focus notification source unavailable"
        );
        // AppKit stops delivering key-up and flags-changed events to our local
        // monitor once another application activates (such as Cmd+Tab). Record
        // the transition atomically so the callback never touches !Send state.
        let handler = RcBlock::new(move |_note: *mut c_void| {
            resignations.fetch_add(1, Ordering::AcqRel);
        });
        let (center, token) = unsafe {
            let token: id = msg_send![
                center,
                addObserverForName:NSApplicationDidResignActiveNotification
                object:sender
                queue:nil
                usingBlock:RcBlock::as_ptr(&handler) as *const c_void
            ];
            anyhow::ensure!(token != nil, "application focus observer unavailable");
            (StrongPtr::retain(center), StrongPtr::retain(token))
        };
        Ok(Self { center, token })
    }
}

impl Drop for FocusObserver {
    fn drop(&mut self) {
        unsafe {
            let _: () = msg_send![*self.center, removeObserver:*self.token];
        }
    }
}

/// An optional monitor scoped to this application and its main thread. It
/// records no text, does not consume events and never monitors other apps.
pub struct InputMonitor {
    presses: Rc<RefCell<Presses>>,
    resignations: Arc<AtomicU64>,
    monitor: StrongPtr,
    _focus: FocusObserver,
}

impl InputMonitor {
    pub fn new() -> anyhow::Result<Self> {
        anyhow::ensure!(
            unsafe { super::from_yes_no(msg_send![class!(NSThread), isMainThread]) },
            "local input monitor requires the main thread"
        );
        let presses = Rc::new(RefCell::new(Presses::default()));
        let resignations = Arc::new(AtomicU64::new(0));
        let (center, app) = unsafe {
            let center: id = msg_send![class!(NSNotificationCenter), defaultCenter];
            (center, NSApp())
        };
        let focus = FocusObserver::new(center, app, resignations.clone())?;
        let state = presses.clone();
        let events_resignations = resignations.clone();
        let handler = RcBlock::new(move |event: *mut c_void| -> *mut c_void {
            let latest = events_resignations.load(Ordering::Acquire);
            let (revision, kind) = state.borrow_mut().observe(latest, event as id);
            // Record dispatch time before shortcut and input-method handling.
            // No key codes, characters, selection data or pointer coordinates.
            if log::log_enabled!(target: "window::input_timing", log::Level::Trace) {
                extern "C" {
                    fn mach_absolute_time() -> u64;
                }
                let now = unsafe { mach_absolute_time() };
                log::trace!(
                    target: "window::input_timing",
                    "native-input {} {} {}",
                    revision,
                    kind,
                    now
                );
            }
            event
        });
        let mask = Mask::NSKeyDownMask
            | Mask::NSKeyUpMask
            | Mask::NSFlagsChangedMask
            | Mask::NSLeftMouseDownMask
            | Mask::NSLeftMouseUpMask
            | Mask::NSLeftMouseDraggedMask
            | Mask::NSRightMouseDownMask
            | Mask::NSRightMouseUpMask
            | Mask::NSRightMouseDraggedMask
            | Mask::NSOtherMouseDownMask
            | Mask::NSOtherMouseUpMask
            | Mask::NSOtherMouseDraggedMask
            | Mask::NSScrollWheelMask;
        let monitor = unsafe {
            let token: id = msg_send![class!(NSEvent),addLocalMonitorForEventsMatchingMask:mask.bits() handler:RcBlock::as_ptr(&handler) as *const c_void];
            anyhow::ensure!(token != nil, "local input monitor unavailable");
            StrongPtr::retain(token)
        };
        Ok(Self {
            presses,
            resignations,
            monitor,
            _focus: focus,
        })
    }

    /// A release observed in a nested event loop doesn't close its parent.
    pub fn idle_revision(&self) -> Result<u64, &'static str> {
        let mut state = self
            .presses
            .try_borrow_mut()
            .map_err(|_| "input observation in progress")?;
        state.sync_resignations(self.resignations.load(Ordering::Acquire));
        if DEPTH.with(|d| d.get() != 0) {
            return Err("native dispatch in progress");
        }
        state.idle_revision()
    }
}

impl Drop for InputMonitor {
    fn drop(&mut self) {
        unsafe {
            let _: () = msg_send![class!(NSEvent),removeMonitor:*self.monitor];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cocoa::appkit::NSEventType;
    use cocoa::foundation::NSPoint;
    use objc::rc::autoreleasepool;

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventCreateScrollWheelEvent2(
            source: *const c_void,
            units: u32,
            wheel_count: u32,
            wheel1: i32,
            wheel2: i32,
            wheel3: i32,
        ) -> *mut c_void;
        fn CGEventSetFlags(event: *mut c_void, flags: u64);
        fn CFRelease(cf: *const c_void);
    }

    #[test]
    fn nested_input_dispatch_ends_only_after_the_outer_call_returns() {
        let outer = Dispatch::enter();
        {
            let _inner = Dispatch::enter();
            assert_eq!(DEPTH.with(Cell::get), 2);
        }
        assert_eq!(DEPTH.with(Cell::get), 1);
        drop(outer);
        assert_eq!(DEPTH.with(Cell::get), 0);
    }
    #[test]
    fn releasing_one_key_does_not_finish_a_drag_or_a_chord() {
        let mut s = Presses::default();
        assert!(s.idle());
        s.key(18, true);
        s.key(18, true);
        s.key(21, true);
        s.modifiers = true;
        s.button(0, true);
        s.key(18, false);
        s.key(21, false);
        assert!(!s.idle());
        s.modifiers = false;
        assert!(!s.idle());
        s.button(0, false);
        assert!(s.idle());
        s.key(21, true);
        s.key(18, false);
        assert!(!s.idle());
        s.key(21, false);
        assert!(s.idle());
    }
    #[test]
    fn deactivation_recovers_across_borrows_threads_and_trailing_events() {
        let off_thread = std::thread::spawn(|| InputMonitor::new().err().map(|e| e.to_string()))
            .join()
            .unwrap();
        assert_eq!(
            off_thread.as_deref(),
            Some("local input monitor requires the main thread")
        );

        autoreleasepool(|| {
            let empty = super::super::nsstring("");
            let key_event = |kind: NSEventType, code: u16, flags: Flags| unsafe {
                let ev = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode_(
                    nil,
                    kind,
                    NSPoint::new(0., 0.),
                    flags,
                    0.,
                    0,
                    nil,
                    *empty,
                    *empty,
                    super::super::to_yes_no(false),
                    code,
                );
                assert!(ev != nil);
                ev
            };
            let mouse_event = |kind: NSEventType, flags: Flags| unsafe {
                let ev = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure_(
                    nil,
                    kind,
                    NSPoint::new(0., 0.),
                    flags,
                    0.,
                    0,
                    nil,
                    0,
                    1,
                    1.0,
                );
                assert!(ev != nil);
                ev
            };
            let scroll_event = |flags: Flags| unsafe {
                let cg = CGEventCreateScrollWheelEvent2(std::ptr::null(), 0, 1, 1, 0, 0);
                assert!(!cg.is_null());
                CGEventSetFlags(cg, flags.bits() as u64);
                let ev: id = msg_send![class!(NSEvent), eventWithCGEvent: cg];
                CFRelease(cg);
                assert!(ev != nil);
                ev
            };

            let (center, sender, other_sender) = unsafe {
                let center: id = msg_send![class!(NSNotificationCenter), new];
                let sender: id = msg_send![class!(NSObject), new];
                let other: id = msg_send![class!(NSObject), new];
                (
                    StrongPtr::new(center),
                    StrongPtr::new(sender),
                    StrongPtr::new(other),
                )
            };
            let post = |center_addr: usize, sender_addr: usize| unsafe {
                let _: () = msg_send![
                    center_addr as id,
                    postNotificationName:NSApplicationDidResignActiveNotification
                    object:sender_addr as id
                ];
            };

            let resignations = Arc::new(AtomicU64::new(0));
            assert!(FocusObserver::new(nil, *sender, resignations.clone()).is_err());
            assert!(FocusObserver::new(*center, nil, resignations.clone()).is_err());
            let observer = FocusObserver::new(*center, *sender, resignations.clone()).unwrap();
            let presses = RefCell::new(Presses::default());
            let observe_ev = |ev: id| {
                presses
                    .borrow_mut()
                    .observe(resignations.load(Ordering::Acquire), ev);
            };
            let check_idle = || {
                let mut s = presses.borrow_mut();
                s.sync_resignations(resignations.load(Ordering::Acquire));
                s.idle_revision()
            };
            assert_eq!(check_idle(), Ok(0));

            observe_ev(key_event(NSFlagsChanged, 55, Flags::NSCommandKeyMask));
            observe_ev(key_event(NSKeyDown, 48, Flags::NSCommandKeyMask));
            observe_ev(mouse_event(NSLeftMouseDown, Flags::NSCommandKeyMask));
            assert_eq!(check_idle(), Err("waiting for a key release"));
            post(*center as usize, *other_sender as usize);
            assert_eq!(check_idle(), Err("waiting for a key release"));
            post(*center as usize, *sender as usize);
            assert_eq!(check_idle(), Ok(4));
            post(*center as usize, *sender as usize);
            assert_eq!(check_idle(), Ok(4));

            {
                let mut held_borrow = presses.borrow_mut();
                held_borrow.observe(
                    resignations.load(Ordering::Acquire),
                    key_event(NSFlagsChanged, 56, Flags::NSShiftKeyMask),
                );
                held_borrow.observe(
                    resignations.load(Ordering::Acquire),
                    mouse_event(NSLeftMouseDown, Flags::NSShiftKeyMask),
                );
                let center_addr = *center as usize;
                let sender_addr = *sender as usize;
                std::thread::spawn(move || post(center_addr, sender_addr))
                    .join()
                    .unwrap();
                assert_eq!(
                    held_borrow.idle_revision(),
                    Err("waiting for a mouse release")
                );
            }
            assert_eq!(check_idle(), Ok(7));

            observe_ev(key_event(NSKeyUp, 48, Flags::NSCommandKeyMask));
            assert_eq!(check_idle(), Ok(8));
            observe_ev(mouse_event(NSLeftMouseDragged, Flags::NSCommandKeyMask));
            assert_eq!(check_idle(), Ok(9));
            observe_ev(mouse_event(NSLeftMouseUp, Flags::NSShiftKeyMask));
            assert_eq!(check_idle(), Ok(10));
            observe_ev(scroll_event(Flags::NSCommandKeyMask));
            assert_eq!(check_idle(), Ok(11));
            observe_ev(mouse_event(NSLeftMouseDown, Flags::NSCommandKeyMask));
            assert_eq!(check_idle(), Err("waiting for a mouse release"));
            observe_ev(mouse_event(NSLeftMouseUp, Flags::NSCommandKeyMask));
            assert_eq!(check_idle(), Ok(13));

            observe_ev(key_event(
                NSKeyDown,
                3,
                Flags::NSShiftKeyMask | Flags::NSControlKeyMask,
            ));
            observe_ev(key_event(
                NSKeyUp,
                3,
                Flags::NSShiftKeyMask | Flags::NSControlKeyMask,
            ));
            assert_eq!(check_idle(), Err("waiting for modifier release"));
            post(*center as usize, *sender as usize);
            observe_ev(key_event(NSKeyDown, 7, Flags::empty()));
            assert_eq!(check_idle(), Err("waiting for a key release"));
            observe_ev(key_event(NSKeyUp, 7, Flags::empty()));
            assert_eq!(check_idle(), Ok(18));

            drop(observer);
            observe_ev(key_event(NSFlagsChanged, 58, Flags::NSAlternateKeyMask));
            post(*center as usize, *sender as usize);
            assert_eq!(check_idle(), Err("waiting for modifier release"));
        });
    }
}
