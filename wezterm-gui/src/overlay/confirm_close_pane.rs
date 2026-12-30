use super::confirm;
use crate::termwindow::{TermWindow, TermWindowNotif};
use mux::pane::Pane;
use mux::tab::Tab;
use mux::Mux;
use std::sync::Arc;
use window::{Connection, ConnectionOps, WindowOps};

pub(crate) enum Close {
    Tab,
    Window,
    Quit,
}

impl TermWindow {
    pub(crate) fn confirm_close(&mut self, tab: &Arc<Tab>, choice: Close) {
        let Some(source) = tab.get_active_pane() else {
            return;
        };
        let tab_id = tab.tab_id();
        let window_id = self.mux_window_id;
        let message = match choice {
            Close::Tab => "🛑 Really kill this tab and all contained panes?",
            Close::Window => "🛑 Really kill this window and all contained tabs and panes?",
            Close::Quit => "🛑 Really Quit WezTerm?",
        };
        self.show_dialog(
            tab,
            crate::termwindow::interaction::InteractionToken::new(self, &source),
            move |mut terminal| confirm::run_confirmation(message, &mut terminal),
            move |term, _, accepted| {
                if !accepted {
                    return Ok(());
                }
                let mux = Mux::get();
                anyhow::ensure!(
                    window_id == term.mux_window_id
                        && mux
                            .get_window(window_id)
                            .is_some_and(|window| window.get_tab_idx_for_id(tab_id).is_some()),
                    "stale confirmation"
                );
                match choice {
                    Close::Tab => {
                        mux.remove_tab(tab_id);
                    }
                    Close::Window => mux.kill_window(window_id),
                    Close::Quit => Connection::get()
                        .expect("GUI thread")
                        .terminate_message_loop(),
                };
                Ok(())
            },
        );
    }

    pub(crate) fn confirm_close_pane(&mut self, pane: &Arc<dyn Pane>, tab: &Arc<Tab>) {
        let window = self.window.clone().unwrap();
        let target = Arc::downgrade(pane);
        let tab_id = tab.tab_id();
        let window_id = self.mux_window_id;
        let pane_id = pane.pane_id();
        let (overlay, response) = super::start_overlay_pane(self, pane, move |_, mut term| {
            confirm::run_confirmation("🛑 Really kill this pane?", &mut term)
        });
        let expected = overlay.pane_id();
        self.assign_overlay_for_pane(pane_id, overlay);
        promise::spawn::spawn(async move {
            let answer = response.await;
            window.notify(TermWindowNotif::Apply(Box::new(move |term| {
                let active = term
                    .pane_state(pane_id)
                    .overlay
                    .as_ref()
                    .map(|o| o.pane.pane_id());
                if active != Some(expected) {
                    return;
                }
                term.cancel_overlay_for_pane(pane_id);
                if !matches!(answer, Ok(true)) || term.mux_window_id != window_id {
                    return;
                }
                let mux = Mux::get();
                let Some(pane) = target.upgrade() else { return };
                if mux
                    .resolve_pane_id(pane_id)
                    .is_some_and(|(_, window, tab)| window == window_id && tab == tab_id)
                    && mux
                        .get_pane(pane_id)
                        .is_some_and(|p| Arc::ptr_eq(&p, &pane))
                {
                    if let Some(tab) = mux.get_tab(tab_id) {
                        tab.kill_pane(pane_id);
                    }
                }
            })));
        })
        .detach();
    }
}
