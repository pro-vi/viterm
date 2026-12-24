//! A pane that runs a command over the left columns of a window's tab area,
//! shown and hidden by `KeyAssignment::ToggleCommandDrawer`.
//!
//! The pane belongs to no tab. While it is shown it has the keyboard, and the
//! active tab's panes stay drawn beside and beneath it, at the size they had.
//! It stays shown when another tab is activated. Hiding it leaves its command
//! running.

use super::command_overlay::{start_command, StartedPane};
use super::{TermWindow, TermWindowNotif, UIItemType};
use ::window::{MousePress, WindowOps};
use config::keyassignment::CommandDrawer;
use config::TermConfig;
use mux::pane::{Pane, PaneId};
use mux::tab::PositionedPane;
use mux::Mux;
use std::sync::Arc;
use wezterm_term::TerminalSize;

#[derive(Default)]
pub struct CommandDrawerState {
    pane: Option<Arc<dyn Pane>>,
    cols: usize,
    shown: bool,
    /// The command is being started; a toggle meanwhile does nothing.
    starting: bool,
    /// The button whose press hid the drawer. Its release goes nowhere else.
    dismissed_by: Option<MousePress>,
}

impl CommandDrawerState {
    pub fn pane(&self) -> Option<&Arc<dyn Pane>> {
        self.pane.as_ref()
    }

    #[cfg(target_os = "macos")]
    pub(super) fn is_starting(&self) -> bool {
        self.starting
    }
}

/// The size of a drawer `cols` wide in a tab area of size `area`.
fn drawer_size(area: TerminalSize, cols: usize) -> TerminalSize {
    let cols = cols.clamp(1, area.cols.max(1));
    TerminalSize {
        cols,
        pixel_width: area.pixel_width / area.cols.max(1) * cols,
        ..area
    }
}

/// True if the pane at `index` covers cells of one listed before it. The
/// panes of a tab never do.
pub(crate) fn is_raised(panes: &[PositionedPane], index: usize) -> bool {
    let cells = |p: &PositionedPane| (p.left, p.top, p.left + p.width, p.top + p.height);
    let (left, top, right, bottom) = cells(&panes[index]);
    panes[..index].iter().any(|below| {
        let (l, t, r, b) = cells(below);
        left < r && l < right && top < b && t < bottom
    })
}

impl TermWindow {
    pub fn is_command_drawer_shown(&self) -> bool {
        self.command_drawer.shown
    }

    pub(super) fn is_command_drawer_pane(&self, pane_id: PaneId) -> bool {
        self.command_drawer
            .pane
            .as_ref()
            .map_or(false, |pane| pane.pane_id() == pane_id)
    }

    /// The pane that is drawn over the tab and has the keyboard while the
    /// drawer is shown: the drawer's own, or the overlay on it (copy mode,
    /// search). A command overlay, or a tab overlay such as a confirmation,
    /// is shown without the drawer.
    pub(super) fn command_drawer_on_top(&self) -> Option<Arc<dyn Pane>> {
        if !self.command_drawer.shown || self.is_command_overlay_shown() {
            return None;
        }
        let pane = self.command_drawer.pane.clone()?;
        let tab = Mux::get().get_active_tab_for_window(self.mux_window_id)?;
        if self.tab_state(tab.tab_id()).overlay.is_some() {
            return None;
        }
        let pane_overlay = self
            .pane_state(pane.pane_id())
            .overlay
            .as_ref()
            .map(|overlay| Arc::clone(&overlay.pane));
        Some(pane_overlay.unwrap_or(pane))
    }

    /// The panes to draw: those of the tab, and the drawer after them when it
    /// is shown. The drawer is then the one active pane.
    pub(super) fn with_command_drawer(
        &self,
        mut panes: Vec<PositionedPane>,
    ) -> Vec<PositionedPane> {
        if let Some(pane) = self.command_drawer_on_top() {
            for pos in &mut panes {
                pos.is_active = false;
            }
            let size = drawer_size(self.terminal_size, self.command_drawer.cols);
            panes.push(PositionedPane {
                index: panes.iter().map(|pos| pos.index + 1).max().unwrap_or(0),
                is_active: true,
                is_zoomed: false,
                left: 0,
                top: 0,
                width: size.cols,
                height: size.rows,
                pixel_width: size.pixel_width,
                pixel_height: size.pixel_height,
                pane,
            });
        }
        panes
    }

    /// The pane that is in view for the user when `active` has the keyboard.
    /// The drawer has the keyboard without taking the tab out of view, so a
    /// client that asks which pane has focus still learns the tab.
    pub(super) fn pane_in_view(&self, active: &Arc<dyn Pane>) -> Arc<dyn Pane> {
        self.command_drawer_on_top()
            .and_then(|_| Mux::get().get_active_tab_for_window(self.mux_window_id))
            .and_then(|tab| tab.get_active_pane())
            .unwrap_or_else(|| Arc::clone(active))
    }

    pub(super) fn resize_command_drawer(&self) {
        if let Some(pane) = self.command_drawer.pane.as_ref() {
            pane.resize(drawer_size(self.terminal_size, self.command_drawer.cols))
                .ok();
        }
    }

    /// Show the drawer, or hide it if it is shown. With no live drawer, start
    /// its command and show it.
    pub(super) fn toggle_command_drawer(&mut self, drawer: &CommandDrawer) {
        if let Some(pane) = self.command_drawer.pane.clone() {
            let show = !self.command_drawer.shown;
            // A command that ended and whose pane exit_behavior kept is
            // closed by a toggle that hides it, and started again by one
            // that shows it.
            if !pane.is_dead() || !show {
                if pane.is_dead() {
                    self.close_command_drawer();
                } else {
                    self.command_drawer.cols = drawer.cols;
                    self.command_drawer.shown = show;
                    self.resize_command_drawer();
                }
                if show {
                    self.hide_command_overlay();
                }
                self.command_drawer_changed();
                return;
            }
            self.close_command_drawer();
        }
        if self.command_drawer.starting {
            return;
        }
        let window = match self.window.clone() {
            Some(window) => window,
            None => return,
        };
        self.command_drawer.starting = true;
        self.command_drawer.cols = drawer.cols;
        let spawn = drawer.command.clone();
        let size = drawer_size(self.terminal_size, drawer.cols);
        let term_config = Arc::new(TermConfig::with_config(self.config.clone()));
        promise::spawn::spawn(async move {
            let started = start_command(spawn, size, term_config)
                .await
                .map(StartedPane::new);
            window.notify(TermWindowNotif::Apply(Box::new(move |tw| {
                tw.command_drawer.starting = false;
                match started {
                    Ok(pane) => {
                        tw.hide_command_overlay();
                        tw.command_drawer.pane = Some(pane.take());
                        tw.command_drawer.shown = true;
                        // The window may have changed size while it started.
                        tw.resize_command_drawer();
                        tw.command_drawer_changed();
                    }
                    Err(err) => log::error!("ToggleCommandDrawer: {:#}", err),
                }
            })));
        })
        .detach();
    }

    /// Hide the drawer, leaving its command running.
    pub(super) fn hide_command_drawer(&mut self) {
        if std::mem::take(&mut self.command_drawer.shown) {
            self.command_drawer_changed();
        }
    }

    /// If the drawer has the keyboard, end it and return true: a close action
    /// then closes it, not the pane beside it.
    pub(super) fn close_command_drawer_on_top(&mut self) -> bool {
        if self.command_drawer_on_top().is_none() {
            return false;
        }
        self.close_command_drawer();
        self.command_drawer_changed();
        true
    }

    /// Hide the drawer and end its command.
    pub(super) fn close_command_drawer(&mut self) {
        self.command_drawer.shown = false;
        if let Some(pane) = self.command_drawer.pane.take() {
            self.forget_command_drawer_pane(pane.pane_id());
            Mux::get().remove_pane(pane.pane_id());
        }
    }

    fn forget_command_drawer_pane(&mut self, pane_id: PaneId) {
        self.cancel_overlay_for_pane(pane_id);
        self.pane_state.borrow_mut().remove(&pane_id);
    }

    /// The mux removed a pane: if it was the drawer's (its command exited),
    /// the next toggle starts the command again.
    pub(super) fn command_drawer_pane_removed(&mut self, pane_id: PaneId) {
        if self.is_command_drawer_pane(pane_id) {
            self.command_drawer.pane = None;
            self.command_drawer.shown = false;
            self.forget_command_drawer_pane(pane_id);
            self.command_drawer_changed();
        }
    }

    /// Tell the drawer's program whether it is seen, and repaint.
    fn command_drawer_changed(&mut self) {
        if let Some(pane) = self.command_drawer.pane.as_ref() {
            pane.focus_changed(self.focused.is_some() && self.command_drawer.shown);
        }
        if let Some(window) = self.window.as_ref() {
            window.invalidate();
        }
        self.update_title();
    }

    /// The x coordinate where the drawer ends, while it is shown.
    pub(super) fn command_drawer_right_edge(&self) -> Option<f32> {
        self.command_drawer_on_top()?;
        let size = drawer_size(self.terminal_size, self.command_drawer.cols);
        if size.cols >= self.terminal_size.cols {
            // It is painted through the padding at the right as well.
            return Some(self.dimensions.pixel_width as f32);
        }
        Some(
            self.get_os_border().left.get() as f32
                + self.padding_left_top().0
                + size.pixel_width as f32
                + self.render_metrics.cell_size.width as f32 / 2.,
        )
    }

    /// A press on the tab beside the drawer hides it and goes no further.
    /// Presses on the tab bar and on a modal act as they always do.
    pub(crate) fn dismiss_command_drawer(
        &mut self,
        press: MousePress,
        x: isize,
        on: Option<&UIItemType>,
    ) -> bool {
        if self.get_modal().is_some() {
            return false;
        }
        let on_tab_area = matches!(
            on,
            None | Some(
                UIItemType::Split(_)
                    | UIItemType::AboveScrollThumb
                    | UIItemType::ScrollThumb
                    | UIItemType::BelowScrollThumb
            )
        );
        let beside = self
            .command_drawer_right_edge()
            .map_or(false, |edge| x as f32 >= edge);
        if !on_tab_area || !beside {
            return false;
        }
        self.hide_command_drawer();
        self.command_drawer.dismissed_by = Some(press);
        true
    }

    /// A new press, or the window losing focus, means the release that was
    /// awaited is not coming.
    pub(super) fn forget_command_drawer_press(&mut self) {
        self.command_drawer.dismissed_by = None;
    }

    /// The release that belongs to a press which hid the drawer.
    pub(super) fn take_command_drawer_release(&mut self, press: &MousePress) -> bool {
        if self.command_drawer.dismissed_by.as_ref() == Some(press) {
            self.command_drawer.dismissed_by = None;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use mux::termwiztermtab::allocate;

    fn at(left: usize, top: usize, width: usize, height: usize) -> PositionedPane {
        PositionedPane {
            index: 0,
            is_active: false,
            is_zoomed: false,
            left,
            top,
            width,
            height,
            pixel_width: 0,
            pixel_height: 0,
            pane: allocate(TerminalSize::default(), Arc::new(config::TermConfig::new())).1,
        }
    }

    #[test]
    fn only_a_pane_over_an_earlier_one_is_raised() {
        // Making a pane needs a mux.
        Mux::set_mux(&Arc::new(Mux::new(None)));
        // Two rows beside a full height split, then a drawer over the left.
        let panes = [
            at(0, 0, 40, 11),
            at(0, 12, 40, 12),
            at(41, 0, 39, 24),
            at(0, 0, 30, 24),
        ];
        let raised: Vec<bool> = (0..4).map(|i| is_raised(&panes, i)).collect();
        assert_eq!(raised, [false, false, false, true]);
    }

    #[test]
    fn a_drawer_is_never_wider_than_the_tab_area() {
        let area = TerminalSize {
            rows: 24,
            cols: 80,
            pixel_width: 800,
            pixel_height: 480,
            dpi: 144,
        };
        let size = |cols| {
            let s = drawer_size(area, cols);
            (s.cols, s.pixel_width, s.rows, s.pixel_height, s.dpi)
        };
        assert_eq!(size(30), (30, 300, 24, 480, 144));
        assert_eq!(size(200), (80, 800, 24, 480, 144));
        assert_eq!(size(0), (1, 10, 24, 480, 144));
    }
}
