//! A pane that runs a command over the whole tab area of a window, shown
//! and hidden by `KeyAssignment::ToggleCommandOverlay` and by the tab bar
//! item that `command_overlay_tab` adds.
//!
//! The pane belongs to no tab. While it is shown, the window renders it, and
//! sends input to it, in place of the active tab's panes, so the panes of
//! every tab keep their size. Hiding it leaves its command running. It is
//! shown over the tab that was active when it was shown, and activating any
//! tab hides it.

#[cfg(target_os = "macos")]
use super::command_drawer::CommandDrawerState;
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
    /// The command that the pane was started with.
    command: Option<SpawnCommand>,
    /// The tab that was active when the overlay was shown; `None` while it
    /// is hidden.
    shown_on_tab: Option<TabId>,
    /// The command is being started; a toggle meanwhile does nothing.
    starting: bool,
    search: crate::overlay::copy::CommandSearch,
}

impl CommandOverlayState {
    pub fn pane(&self) -> Option<&Arc<dyn Pane>> {
        self.pane.as_ref()
    }

    /// A shown overlay is in use, and is lost with this window. A hidden one
    /// is too, unless its command is `tab_item`, the one that the tab bar of
    /// the next window offers as well. A key may give it another label.
    #[cfg(target_os = "macos")]
    fn is_lost_with_window(&self, tab_item: Option<&SpawnCommand>) -> bool {
        let unlabeled = |command: &SpawnCommand| SpawnCommand {
            label: None,
            ..command.clone()
        };
        self.pane.is_some()
            && (self.shown_on_tab.is_some()
                || self.command.as_ref().map(unlabeled) != tab_item.map(unlabeled))
    }
}

/// A started pane on its way to the window. If the window is gone before it
/// arrives, dropping this removes the pane from the mux, which ends its
/// command; otherwise nothing would.
pub(super) struct StartedPane(Option<Arc<dyn Pane>>);

impl StartedPane {
    pub(super) fn new(pane: Arc<dyn Pane>) -> Self {
        Self(Some(pane))
    }

    pub(super) fn take(mut self) -> Arc<dyn Pane> {
        self.0.take().expect("taken once")
    }
}

impl Drop for StartedPane {
    fn drop(&mut self) {
        if let Some(pane) = self.0.take() {
            Mux::get().remove_pane(pane.pane_id());
        }
    }
}

impl TermWindow {
    fn current_tab_id(&self) -> Option<TabId> {
        Mux::get()
            .get_active_tab_for_window(self.mux_window_id)
            .map(|tab| tab.tab_id())
    }

    /// The overlay's pane while it is shown. Checking the active tab here,
    /// and not only when the window hears that it changed, keeps the overlay
    /// off another tab in the moment between the two.
    pub(super) fn shown_command_overlay(&self) -> Option<Arc<dyn Pane>> {
        let shown_on_tab = self.command_overlay.shown_on_tab?;
        if self.current_tab_id() == Some(shown_on_tab) {
            self.command_overlay.pane.clone()
        } else {
            None
        }
    }

    /// The commands of the overlay and the drawer. A hidden command still owns
    /// its PTY. A command in transit does not have a stable pane identity until
    /// its notification has been applied.
    #[cfg(target_os = "macos")]
    pub(crate) fn resident_commands(&self) -> Result<Vec<&Arc<dyn Pane>>, &'static str> {
        if self.command_overlay.starting || self.command_drawer.is_starting() {
            return Err("local command starting");
        }
        let both = [self.command_overlay.pane(), self.command_drawer.pane()];
        Ok(both.iter().flatten().copied().collect())
    }

    /// Where a command runs, and its pane, if ending this window's process
    /// would end it while it is in use, or although the next window neither
    /// starts it by itself nor offers it in its tab bar.
    #[cfg(target_os = "macos")]
    pub(crate) fn command_to_lose(&self) -> Option<(&'static str, &Arc<dyn Pane>)> {
        let tab_item = self.config.command_overlay_tab.as_ref();
        if self.command_overlay.is_lost_with_window(tab_item) {
            return Some(("command overlay", self.command_overlay.pane()?));
        }
        let has_strip = self.config.command_drawer_strip.is_some();
        if self.command_drawer.is_lost_with_window(has_strip) {
            return Some(("command drawer", self.command_drawer.pane()?));
        }
        None
    }

    pub(crate) fn command_search_history(
        &self,
        pane: &Arc<dyn Pane>,
    ) -> Option<crate::overlay::copy::CommandSearch> {
        let command = self.command_overlay.pane()?;
        Arc::ptr_eq(command, pane).then(|| Arc::clone(&self.command_overlay.search))
    }

    pub fn is_command_overlay_shown(&self) -> bool {
        self.shown_command_overlay().is_some()
    }

    /// The pane to draw over the tab area and send input to while the
    /// overlay is shown: the overlay's pane, or the overlay on that pane
    /// (copy mode, search). A tab overlay on the covered tab, such as a
    /// confirmation or the launcher, is drawn instead, so that it is not
    /// hidden behind this one.
    pub(super) fn command_overlay_on_top(&self) -> Option<Arc<dyn Pane>> {
        let pane = self.shown_command_overlay()?;
        let tab_id = self.command_overlay.shown_on_tab?;
        if self.tab_state(tab_id).overlay.is_some() {
            return None;
        }
        let pane_overlay = self
            .pane_state(pane.pane_id())
            .overlay
            .as_ref()
            .map(|overlay| Arc::clone(&overlay.pane));
        Some(pane_overlay.unwrap_or(pane))
    }

    /// Show the overlay, or hide it if it is shown. With no live overlay,
    /// start `spawn` in one and show it.
    pub(super) fn toggle_command_overlay(&mut self, spawn: &SpawnCommand) {
        self.hide_command_drawer();
        if let Some(pane) = self.command_overlay.pane.clone() {
            let shown = self.is_command_overlay_shown();
            if !pane.is_dead() {
                self.command_overlay.shown_on_tab =
                    if shown { None } else { self.current_tab_id() };
                self.command_overlay_changed();
                return;
            }
            // Its command ended and exit_behavior kept its pane: a toggle
            // that would hide it closes it, and one that would show it starts
            // the command again.
            self.close_command_overlay();
            if shown {
                self.command_overlay_changed();
                return;
            }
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
        let command = spawn.clone();
        let size = self.terminal_size;
        let term_config = Arc::new(TermConfig::with_config(self.config.clone()));
        promise::spawn::spawn(async move {
            let started = start_command(spawn, size, term_config)
                .await
                .map(StartedPane::new);
            window.notify(TermWindowNotif::Apply(Box::new(move |tw| {
                tw.command_overlay.starting = false;
                match started {
                    Ok(pane) => {
                        tw.command_overlay.pane = Some(pane.take());
                        tw.command_overlay.command = Some(command);
                        tw.command_overlay.shown_on_tab = tw.current_tab_id();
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

    /// Hide the overlay, leaving its command running.
    pub(super) fn hide_command_overlay(&mut self) {
        if self.command_overlay.shown_on_tab.take().is_some() {
            self.command_overlay_changed();
        }
    }

    /// If the overlay is drawn over the tabs, end it and return true: a
    /// close action then closes what the user sees, not the covered pane.
    pub(super) fn close_command_overlay_on_top(&mut self) -> bool {
        if self.command_overlay_on_top().is_none() {
            return false;
        }
        self.close_command_overlay();
        self.command_overlay_changed();
        true
    }

    /// Hide the overlay and end its command.
    pub(super) fn close_command_overlay(&mut self) {
        self.command_overlay.shown_on_tab = None;
        if let Some(pane) = self.command_overlay.pane.take() {
            self.forget_command_overlay_pane(pane.pane_id());
            Mux::get().remove_pane(pane.pane_id());
            if let Some(window) = self.window.as_ref() {
                window.invalidate();
            }
        }
    }

    /// Drop the window's state for the overlay's pane, including a copy
    /// mode or search overlay on it and the key table that came with it.
    fn forget_command_overlay_pane(&mut self, pane_id: PaneId) {
        self.command_overlay.search = Default::default();
        self.cancel_overlay_for_pane(pane_id);
        self.pane_state.borrow_mut().remove(&pane_id);
    }

    /// The mux window changed, which includes its active tab changing: if
    /// the overlay was shown over another tab, it is hidden now, so it stays
    /// hidden when that tab is activated again.
    pub(super) fn command_overlay_window_changed(&mut self) {
        if !self.is_command_overlay_shown() {
            self.hide_command_overlay();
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
            self.forget_command_overlay_pane(pane_id);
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

pub(super) async fn start_command(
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

#[cfg(all(test, target_os = "macos"))]
mod test {
    use super::*;
    use mux::termwiztermtab::allocate;

    fn pane() -> Arc<dyn Pane> {
        Mux::set_mux(&Arc::new(Mux::new(None)));
        allocate(TerminalSize::default(), Arc::new(TermConfig::new())).1
    }

    #[test]
    fn a_reopen_waits_for_a_drawer_but_not_for_a_closed_strip() {
        let closed = CommandDrawerState::holding(pane(), false);
        let open = CommandDrawerState::holding(pane(), true);
        assert!(!CommandDrawerState::default().is_lost_with_window(true));
        assert!(!closed.is_lost_with_window(true), "closed strip");
        assert!(open.is_lost_with_window(true), "open drawer");
        assert!(closed.is_lost_with_window(false), "drawer of no strip");
    }

    #[test]
    fn a_reopen_waits_for_an_overlay_but_not_for_the_hidden_one_of_the_tab_bar() {
        let command = |name: &str, label: Option<&str>| SpawnCommand {
            args: Some(vec![name.to_string()]),
            label: label.map(str::to_string),
            ..Default::default()
        };
        let overlay = |shown_on_tab| CommandOverlayState {
            pane: Some(pane()),
            command: Some(command("top", None)),
            shown_on_tab,
            ..Default::default()
        };
        let item = command("top", Some("Load"));
        let (shown, hidden) = (overlay(Some(1)), overlay(None));
        assert!(!CommandOverlayState::default().is_lost_with_window(None));
        assert!(!hidden.is_lost_with_window(Some(&item)), "hidden item");
        assert!(shown.is_lost_with_window(Some(&item)), "shown item");
        assert!(hidden.is_lost_with_window(None), "no item");
        let other = command("vi", Some("Load"));
        assert!(hidden.is_lost_with_window(Some(&other)), "another item");
    }
}
