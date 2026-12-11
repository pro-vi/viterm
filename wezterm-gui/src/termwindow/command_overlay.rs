//! A pane that runs a command over the whole tab area of a window, shown
//! and hidden by `KeyAssignment::ToggleCommandOverlay`.
//!
//! The pane belongs to no tab. While it is shown, the window renders it, and
//! sends input to it, in place of the active tab's panes, so the panes of
//! every tab keep their size. Hiding it leaves its command running. It is
//! shown over the tab that was active when it was shown, and activating
//! another tab hides it.

use super::{TermWindow, TermWindowNotif};
use ::window::WindowOps;
use anyhow::{anyhow, Context};
use config::keyassignment::SpawnCommand;
use config::TermConfig;
use mux::activity::Activity;
use mux::pane::{Pane, PaneId};
use mux::tab::TabId;
use mux::Mux;
use std::sync::Arc;
use wezterm_term::TerminalSize;

/// The command runs in the GUI process's own local domain, so it runs on the
/// machine that shows the window, also when the window is attached to a mux
/// server elsewhere.
const LOCAL_DOMAIN: &str = "local";

#[derive(Default)]
pub struct CommandOverlayState {
    pane: Option<Arc<dyn Pane>>,
    /// The tab that was active when the overlay was shown; `None` while it
    /// is hidden.
    shown_on_tab: Option<TabId>,
    /// The command is being started; a toggle meanwhile does nothing.
    starting: bool,
}

impl CommandOverlayState {
    pub fn pane(&self) -> Option<&Arc<dyn Pane>> {
        self.pane.as_ref()
    }
}

impl TermWindow {
    /// The tab the overlay is shown over: the window's active tab.
    fn command_overlay_tab(&self) -> Option<TabId> {
        Mux::get()
            .get_active_tab_for_window(self.mux_window_id)
            .map(|tab| tab.tab_id())
    }

    /// The overlay's pane while it is shown. Checking the active tab here,
    /// and not only when the window hears that it changed, keeps the overlay
    /// off another tab in the moment between the two.
    pub(super) fn shown_command_overlay(&self) -> Option<Arc<dyn Pane>> {
        let shown_on_tab = self.command_overlay.shown_on_tab?;
        if self.command_overlay_tab() == Some(shown_on_tab) {
            self.command_overlay.pane.clone()
        } else {
            None
        }
    }

    pub fn is_command_overlay_shown(&self) -> bool {
        self.shown_command_overlay().is_some()
    }

    /// Show the overlay, or hide it if it is shown. With no live overlay,
    /// start `spawn` in one and show it.
    pub(super) fn toggle_command_overlay(&mut self, spawn: &SpawnCommand) {
        if let Some(pane) = self.command_overlay.pane.as_ref() {
            if !pane.is_dead() {
                self.command_overlay.shown_on_tab = if self.is_command_overlay_shown() {
                    None
                } else {
                    self.command_overlay_tab()
                };
                self.command_overlay_changed();
                return;
            }
            self.close_command_overlay();
        }
        if self.command_overlay.starting {
            return;
        }
        let window = match self.window.clone() {
            Some(window) => window,
            None => return,
        };
        self.command_overlay.starting = true;
        let spawn = spawn.clone();
        let size = self.terminal_size;
        let term_config = Arc::new(TermConfig::with_config(self.config.clone()));
        promise::spawn::spawn(async move {
            let started = start_command(spawn, size, term_config).await;
            window.notify(TermWindowNotif::Apply(Box::new(move |tw| {
                tw.command_overlay.starting = false;
                match started {
                    Ok(pane) => {
                        tw.command_overlay.pane = Some(pane);
                        tw.command_overlay.shown_on_tab = tw.command_overlay_tab();
                        // The window may have changed size while it started.
                        tw.resize_overlays();
                        tw.command_overlay_changed();
                    }
                    Err(err) => log::error!("ToggleCommandOverlay: {:#}", err),
                }
            })));
        })
        .detach();
    }

    /// Hide the overlay and end its command.
    pub(super) fn close_command_overlay(&mut self) {
        self.command_overlay.shown_on_tab = None;
        if let Some(pane) = self.command_overlay.pane.take() {
            Mux::get().remove_pane(pane.pane_id());
            if let Some(window) = self.window.as_ref() {
                window.invalidate();
            }
        }
    }

    /// The mux window changed, which includes its active tab changing: if
    /// the overlay was shown over another tab, it is hidden now, so it stays
    /// hidden when that tab is activated again.
    pub(super) fn command_overlay_window_changed(&mut self) {
        if self.command_overlay.shown_on_tab.is_some() && !self.is_command_overlay_shown() {
            self.command_overlay.shown_on_tab = None;
            self.command_overlay_changed();
        }
    }

    /// The mux removed a pane: if it was the overlay's (its command exited),
    /// the overlay is gone, and the next toggle starts the command again.
    pub(super) fn command_overlay_pane_removed(&mut self, pane_id: PaneId) {
        if self
            .command_overlay
            .pane
            .as_ref()
            .map(|pane| pane.pane_id())
            == Some(pane_id)
        {
            self.command_overlay.pane = None;
            self.command_overlay.shown_on_tab = None;
            self.command_overlay_changed();
        }
    }

    /// After the overlay was shown or hidden: tell its pane whether it has
    /// the window's focus, so that its program can tell whether it is seen,
    /// and repaint. The panes of the tabs are not told, so that covering
    /// them changes nothing for their programs.
    fn command_overlay_changed(&mut self) {
        if let Some(pane) = self.command_overlay.pane.as_ref() {
            pane.focus_changed(self.focused.is_some() && self.is_command_overlay_shown());
        }
        if let Some(window) = self.window.as_ref() {
            window.invalidate();
        }
        self.update_title();
    }
}

async fn start_command(
    spawn: SpawnCommand,
    size: TerminalSize,
    term_config: Arc<TermConfig>,
) -> anyhow::Result<Arc<dyn Pane>> {
    let mux = Mux::get();
    let _activity = Activity::new();
    let domain = mux
        .get_domain_by_name(LOCAL_DOMAIN)
        .ok_or_else(|| anyhow!("no domain named {LOCAL_DOMAIN}"))?;
    let (command, cwd) = crate::spawn::command_for_spawn(&spawn)?;
    let pane = domain
        .spawn_pane(size, command, cwd)
        .await
        .context("spawn_pane")?;
    pane.set_config(term_config);
    Ok(pane)
}
