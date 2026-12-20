//! Keep local event bookkeeping independent of the focused pane. AppKit may
//! consume a key for a menu equivalent or an input method before keyDown:.
use block2::RcBlock;
use cocoa::appkit::{NSEvent, NSEventMask as Mask, NSEventModifierFlags as Flags, NSEventType::*};
use cocoa::base::{id, nil};
use objc::rc::StrongPtr;
use objc::{class, msg_send, sel, sel_impl};
use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::ffi::c_void;
use std::rc::Rc;

#[derive(Default)]
struct Presses {
    keys: BTreeSet<u16>,
    buttons: BTreeSet<isize>,
    modifiers: bool,
    revision: u64,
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
    fn observe(&mut self, event: id) {
        self.revision = self.revision.wrapping_add(1);
        unsafe {
            // Record dispatch time before shortcut and input-method handling.
            // No key codes, characters, selection data or pointer coordinates.
            if log::log_enabled!(target:"window::input_timing",log::Level::Trace) {
                extern "C" {
                    fn mach_absolute_time() -> u64;
                }
                let now = mach_absolute_time();
                let kind = match event.eventType() {
                    NSKeyDown if event.isARepeat() => "repeat",
                    NSKeyDown => "down",
                    NSKeyUp => "up",
                    NSLeftMouseDown | NSRightMouseDown | NSOtherMouseDown => "press",
                    NSLeftMouseDragged | NSRightMouseDragged | NSOtherMouseDragged => "drag",
                    NSLeftMouseUp | NSRightMouseUp | NSOtherMouseUp => "release",
                    NSScrollWheel => "scroll",
                    _ => "modifiers",
                };
                log::trace!(target: "window::input_timing", "native-input {} {} {}", self.revision, kind, now);
            }
            self.modifiers = event.modifierFlags().intersects(
                Flags::NSShiftKeyMask
                    | Flags::NSControlKeyMask
                    | Flags::NSAlternateKeyMask
                    | Flags::NSCommandKeyMask,
            );
            match event.eventType() {
                NSKeyDown => self.key(event.keyCode(), true),
                NSKeyUp => self.key(event.keyCode(), false),
                NSLeftMouseDown | NSRightMouseDown | NSOtherMouseDown | NSLeftMouseDragged
                | NSRightMouseDragged | NSOtherMouseDragged => {
                    self.button(event.buttonNumber() as isize, true)
                }
                NSLeftMouseUp | NSRightMouseUp | NSOtherMouseUp => {
                    self.button(event.buttonNumber() as isize, false)
                }
                _ => {}
            }
        }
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

/// An optional monitor scoped to this application and its main thread. It
/// records no text, does not consume events and never monitors other apps.
pub struct InputMonitor {
    presses: Rc<RefCell<Presses>>,
    monitor: StrongPtr,
}

impl InputMonitor {
    pub fn new() -> anyhow::Result<Self> {
        let presses = Rc::new(RefCell::new(Presses::default()));
        let state = presses.clone();
        let handler = RcBlock::new(move |event: *mut c_void| -> *mut c_void {
            state.borrow_mut().observe(event as id);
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
        Ok(Self { presses, monitor })
    }

    /// A release observed in a nested event loop doesn't close its parent.
    pub fn idle_revision(&self) -> Result<u64, &'static str> {
        let state = self
            .presses
            .try_borrow()
            .map_err(|_| "input observation in progress")?;
        if DEPTH.with(|d| d.get() != 0) {
            return Err("native dispatch in progress");
        }
        if state.idle() {
            return Ok(state.revision);
        }
        if !state.keys.is_empty() {
            return Err("waiting for a key release");
        }
        if !state.buttons.is_empty() {
            return Err("waiting for a mouse release");
        }
        Err("waiting for modifier release")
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
}
