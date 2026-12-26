use crate::termwindow::box_model::ComputedElement;
use crate::TermWindow;
use config::keyassignment::KeyAssignment;
use downcast_rs::{impl_downcast, Downcast};
use std::cell::Ref;
use wezterm_term::{KeyCode, KeyModifiers, MouseEvent};

pub trait Modal: Downcast {
    fn perform_assignment(
        &self,
        _assignment: &KeyAssignment,
        _term_window: &mut TermWindow,
    ) -> bool {
        false
    }
    fn mouse_event(&self, event: MouseEvent, term_window: &mut TermWindow) -> anyhow::Result<()>;
    fn key_down(
        &self,
        key: KeyCode,
        mods: KeyModifiers,
        term_window: &mut TermWindow,
    ) -> anyhow::Result<bool>;
    /// Called for a key down that `key_down` passed on and no key
    /// assignment took. Returns true when the key should go on to the pane,
    /// as when the modal closed itself for it; by default it goes no further.
    fn key_down_unbound(
        &self,
        key: KeyCode,
        mods: KeyModifiers,
        term_window: &mut TermWindow,
    ) -> bool {
        self.key_down(key, mods, term_window).ok();
        false
    }
    /// Called for multi-character composed input (such as IME commits).
    /// Returns true when the modal consumed the text and it must not reach
    /// the underlying pane.
    fn composed_text(&self, _text: &str, _term_window: &mut TermWindow) -> bool {
        false
    }
    /// True while this modal holds keyboard focus away from the active pane
    /// so the pane renders unfocused.
    fn unfocuses_pane(&self) -> bool {
        false
    }
    fn computed_element(
        &self,
        term_window: &mut TermWindow,
    ) -> anyhow::Result<Ref<'_, [ComputedElement]>>;
    fn reconfigure(&self, term_window: &mut TermWindow);
}
impl_downcast!(Modal);
