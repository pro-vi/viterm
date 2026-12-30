use crate::termwindow::TermWindowNotif;
use crate::TermWindow;
use config::keyassignment::{ClipboardCopyDestination, ClipboardPasteSource};
use mux::pane::Pane;
use mux::Mux;
use std::sync::Arc;
use window::{Clipboard, WindowOps};

impl TermWindow {
    pub fn copy_to_clipboard(&self, clipboard: ClipboardCopyDestination, text: String) {
        let clipboard = match clipboard {
            ClipboardCopyDestination::Clipboard => [Some(Clipboard::Clipboard), None],
            ClipboardCopyDestination::PrimarySelection => [Some(Clipboard::PrimarySelection), None],
            ClipboardCopyDestination::ClipboardAndPrimarySelection => [
                Some(Clipboard::Clipboard),
                Some(Clipboard::PrimarySelection),
            ],
        };
        for &c in &clipboard {
            if let Some(c) = c {
                self.window.as_ref().unwrap().set_clipboard(c, text.clone());
            }
        }
    }

    fn pane_overlay_owner(&self, pane: &Arc<dyn Pane>) -> Option<mux::pane::PaneId> {
        self.pane_state.borrow().iter().find_map(|(&id, state)| {
            let overlay = state.overlay.as_ref()?;
            Arc::ptr_eq(&overlay.pane, pane).then_some(id)
        })
    }

    // A dialog can have its own pane id without being a split. Remember
    // its containing tab while it is still open, just as for a normal pane.
    pub(crate) fn input_target_tab(&self, pane: &Arc<dyn Pane>) -> Option<mux::tab::TabId> {
        let mux = Mux::get();
        if let Some((_, _, id)) = mux.resolve_pane_id(pane.pane_id()) {
            return Some(id);
        }
        let is_target = |overlay: &super::OverlayState| Arc::ptr_eq(&overlay.pane, pane);
        for (&id, state) in self.tab_state.borrow().iter() {
            if state.overlay.as_ref().is_some_and(is_target) {
                return Some(id);
            }
        }
        mux.resolve_pane_id(self.pane_overlay_owner(pane)?)
            .map(|(_, _, id)| id)
    }

    pub(crate) fn owns_input_target(
        &self,
        pane: &Arc<dyn Pane>,
        tab: Option<mux::tab::TabId>,
    ) -> bool {
        let mux = Mux::get();
        let Some(registered) = mux.get_pane(pane.pane_id()) else {
            return false;
        };
        let matches = |owned: &Arc<dyn Pane>| {
            Arc::ptr_eq(owned, pane)
                || self
                    .pane_state
                    .borrow()
                    .get(&owned.pane_id())
                    .and_then(|state| state.overlay.as_ref())
                    .is_some_and(|overlay| Arc::ptr_eq(&overlay.pane, pane))
        };
        let Some(tab_id) = tab else {
            // A hidden command still has a live PTY but no containing tab.
            // A split confirmation has its own registered pane even after
            // the split exits. Check the pane it was opened for as well.
            let owner = self
                .pane_overlay_owner(pane)
                .unwrap_or(registered.pane_id());
            return mux.resolve_pane_id(owner).is_none()
                && mux.get_pane(owner).is_some_and(|live| matches(&live));
        };
        if mux.window_containing_tab(tab_id) != Some(self.mux_window_id) {
            return false;
        }
        let Some(tab) = mux.get_tab(tab_id) else {
            return false;
        };
        if self
            .tab_state
            .borrow()
            .get(&tab_id)
            .and_then(|state| state.overlay.as_ref())
            .is_some_and(|overlay| Arc::ptr_eq(&overlay.pane, pane))
        {
            return Arc::ptr_eq(pane, &registered);
        }
        // Removing a pane updates the registry immediately. Spawning a
        // workspace can delay pruning the old split from the tab.
        tab.iter_panes_ignoring_zoom().iter().any(|pos| {
            matches(&pos.pane)
                && mux
                    .get_pane(pos.pane.pane_id())
                    .is_some_and(|live| Arc::ptr_eq(&live, &pos.pane))
        })
    }

    pub fn paste_from_clipboard(&mut self, pane: &Arc<dyn Pane>, clipboard: ClipboardPasteSource) {
        let source = Arc::downgrade(pane);
        let owner = self.mux_window_id;
        let tab = self.input_target_tab(pane);
        log::trace!(
            "paste_from_clipboard in pane {} {:?}",
            pane.pane_id(),
            clipboard
        );
        self.with_clipboard(&clipboard, move |term, clip| {
            if owner == term.mux_window_id {
                if let Some(pane) = source.upgrade().filter(|p| term.owns_input_target(p, tab)) {
                    pane.send_paste(clip).ok();
                }
            }
        });
        self.maybe_scroll_to_bottom_for_input(pane);
    }

    pub(super) fn paste_into_panel<M: super::modal::Modal>(
        &self,
        source: &ClipboardPasteSource,
        paste: fn(&M, &str, &mut Self),
    ) {
        let revision = self.modal_revision.get();
        self.with_clipboard(source, move |term, clip| {
            if term.modal_revision.get() == revision {
                if let Some(modal) = term.get_modal() {
                    if let Some(panel) = modal.downcast_ref::<M>() {
                        paste(panel, clip, term);
                    }
                }
            }
        });
    }

    fn with_clipboard(
        &self,
        source: &ClipboardPasteSource,
        apply: impl FnOnce(&mut Self, &str) + Send + Sync + 'static,
    ) {
        let Some(window) = self.window.clone() else {
            return;
        };
        let clipboard = match source {
            ClipboardPasteSource::Clipboard => Clipboard::Clipboard,
            ClipboardPasteSource::PrimarySelection => Clipboard::PrimarySelection,
        };
        let pending = wezterm_client::pane::begin_input();
        let future = window.get_clipboard(clipboard);
        promise::spawn::spawn(async move {
            if let Ok(clip) = future.await {
                window.notify(TermWindowNotif::Apply(Box::new(move |term| {
                    let _pending = pending;
                    apply(term, &clip);
                })));
            }
        })
        .detach();
    }
}
