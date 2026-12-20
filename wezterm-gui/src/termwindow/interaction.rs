//! Action ownership stays on the GUI thread. A queued operation can
//! carry a lease, but never the Lua state itself.
use super::{TermWindow, TermWindowNotif};
use crate::scripting::guiwin::GuiWin;
use anyhow::{ensure, Context};
use config::keyassignment::{EventName, KeyAssignment};
use mux::pane::Pane;
use mux::tab::Tab;
use mux::termwiztermtab::TermWizTerminal;
use mux::window::WindowId;
use mux_lua::MuxPane;
use std::sync::{Arc, Weak};
use window::WindowOps;

pub(crate) use config::lua::{ActionOwner, BindingOwners};

/// A terminal pane can be covered by a different overlay with the same
/// pane id. Check object identity as well as the containing mux window.
#[derive(Clone)]
pub(crate) struct InteractionToken {
    pub owner: ActionOwner,
    source: Weak<dyn Pane>,
    window_id: WindowId,
}

impl InteractionToken {
    pub fn new(term: &TermWindow, pane: &Arc<dyn Pane>) -> Self {
        Self {
            owner: term.action_owner().clone(),
            source: Arc::downgrade(pane),
            window_id: term.mux_window_id,
        }
    }

    // A caller may have just replaced the window configuration. Its
    // interpreter does not own the commands in the new input map.
    pub fn for_bindings(term: &TermWindow, pane: &Arc<dyn Pane>) -> Self {
        Self {
            owner: term.input_owner.clone(),
            ..Self::new(term, pane)
        }
    }

    pub fn source(&self, term: &TermWindow) -> Option<Arc<dyn Pane>> {
        if term.mux_window_id != self.window_id {
            return None;
        }
        let pane = self.source.upgrade()?;
        let active = term.get_active_pane_or_overlay()?;
        Arc::ptr_eq(&active, &pane).then_some(pane)
    }

    pub fn perform(&self, term: &mut TermWindow, assignment: &KeyAssignment) -> anyhow::Result<()> {
        let pane = self
            .source(term)
            .context("the original pane is no longer active")?;
        term.perform_from(&self.owner, &pane, assignment)
    }
}

impl TermWindow {
    pub(crate) fn action_owner(&self) -> &ActionOwner {
        self.dispatch_owner.as_ref().unwrap_or(&self.input_owner)
    }

    pub(crate) fn perform_from(
        &mut self,
        owner: &ActionOwner,
        pane: &Arc<dyn Pane>,
        assignment: &KeyAssignment,
    ) -> anyhow::Result<()> {
        let previous = self.dispatch_owner.replace(owner.clone());
        let result = self.perform_key_assignment(pane, assignment);
        self.dispatch_owner = previous;
        result.map(|_| ())
    }

    /// Only the terminal presentation and its result travel to the
    /// worker. The original action stays here until this exact overlay
    /// finishes. EOF and replacement are not user cancellation.
    pub(crate) fn show_dialog<R, F, C>(
        &mut self,
        tab: &Arc<Tab>,
        mut token: InteractionToken,
        run: F,
        finish: C,
    ) where
        R: Send + Sync + 'static,
        F: FnOnce(TermWizTerminal) -> anyhow::Result<R> + Send + 'static,
        C: FnOnce(&mut TermWindow, InteractionToken, R) -> anyhow::Result<()>
            + Send
            + Sync
            + 'static,
    {
        let window = self.window.as_ref().unwrap().clone();
        let tab_id = tab.tab_id();
        // Replacing a tab-wide dialog removes its pane. Bind the new
        // result to the pane actually revealed underneath, including
        // a pane-specific overlay, and keep the initiating Lua owner.
        if self
            .tab_state(tab_id)
            .overlay
            .as_ref()
            .is_some_and(|old| token.source.ptr_eq(&Arc::downgrade(&old.pane)))
        {
            self.cancel_overlay_for_tab(tab_id, None);
            let Some(underlying) = self.get_active_pane_or_overlay() else {
                return;
            };
            token.source = Arc::downgrade(&underlying);
        }
        let (terminal, overlay) = crate::overlay::allocate_for_tab(self, tab);
        let expected = overlay.pane_id();
        self.assign_overlay(tab_id, overlay);
        let task = promise::spawn::spawn_into_new_thread(move || run(terminal));
        promise::spawn::spawn(async move {
            let result = task.await;
            let pending = wezterm_client::pane::begin_input();
            window.notify(TermWindowNotif::Apply(Box::new(move |term| {
                let _pending = pending;
                let installed = term
                    .tab_state(tab_id)
                    .overlay
                    .as_ref()
                    .map(|o| o.pane.pane_id());
                if installed != Some(expected) {
                    return;
                }
                term.cancel_overlay_for_tab(tab_id, Some(expected));
                match result {
                    Ok(value) => {
                        if finish(term, token, value).is_err() {
                            log::error!(
                                "The original dialog action or pane is no longer available"
                            );
                        }
                    }
                    Err(_) => log::error!("Dialog ended without a result"),
                }
            })));
        })
        .detach();
    }
}

impl InteractionToken {
    pub(super) fn dispatch_panel<M: super::modal::Modal>(
        &self,
        term: &mut TermWindow,
        panel: &M,
        action: &KeyAssignment,
        keep_open: bool,
        result: impl for<'lua> mlua::IntoLua<'lua> + 'static,
    ) {
        if !term.get_modal().is_some_and(|current| {
            current
                .downcast_ref::<M>()
                .is_some_and(|model| std::ptr::eq(panel, model))
        }) {
            return;
        }
        let Ok((name, _, pane)) = self.callback(term, action) else {
            log::error!("The panel's original pane is unavailable");
            return;
        };
        if !keep_open {
            term.cancel_modal();
        }
        let window = GuiWin::for_modal(term);
        if self.owner.emit(name, (window, Some(pane), result)).is_err() {
            log::error!("The original panel action is unavailable");
        }
    }

    pub fn callback(
        &self,
        term: &TermWindow,
        action: &KeyAssignment,
    ) -> anyhow::Result<(EventName, GuiWin, MuxPane)> {
        let pane = self.source(term).context("the original pane went away")?;
        let KeyAssignment::EmitEvent(name) = action else {
            anyhow::bail!("expected a callback action")
        };
        ensure!(!name.name.is_empty(), "missing callback");
        Ok((name.clone(), GuiWin::new(term), MuxPane(pane.pane_id())))
    }
}
