//! A pane that runs a command over the left columns of a window's tab area,
//! shown and hidden by `KeyAssignment::ToggleCommandDrawer`.
//!
//! The pane belongs to no tab. While it is shown it has the keyboard, and the
//! active tab's panes stay drawn beside and beneath it, at the size they had.
//! It stays shown when another tab is activated. Hiding it leaves its command
//! running.
//!
//! With `command_drawer_strip` configured, the window keeps a few columns free
//! at its left edge. The drawer's pane starts with the window and, while the
//! drawer is hidden, is drawn there, that narrow and without the keyboard. The
//! drawer's columns begin where the strip's do, so it covers the strip too.
//!
//! With `slide_ms` it slides between the two widths: its right edge moves by
//! pixels, and its pane has the columns that fit. Who has the keyboard changes
//! at once.

use super::command_overlay::{start_command, StartedPane};
use super::resize::command_drawer_strip_width;
use super::{MouseCapture, TermWindow, TermWindowNotif, UIItemType};
use ::window::{MouseEvent, MousePress, WindowOps};
use config::keyassignment::{CommandDrawer, SpawnCommand};
use config::{DimensionContext, TermConfig};
use mux::pane::{Pane, PaneId};
use mux::tab::PositionedPane;
use mux::Mux;
use std::sync::Arc;
use std::time::{Duration, Instant};
use wezterm_term::TerminalSize;

#[derive(Default)]
pub struct CommandDrawerState {
    pane: Option<Arc<dyn Pane>>,
    cols: usize,
    shown: bool,
    /// The command is being started.
    starting: bool,
    /// Show the drawer once the command has started.
    show_when_started: bool,
    /// The button whose press hid the drawer. Its release goes nowhere else.
    dismissed_by: Option<MousePress>,
    /// The command the pane was started with, if it was the strip's.
    strip_command: Option<SpawnCommand>,
    /// While it slides open or shut: how much of the time from the strip to
    /// the open drawer it is past, 0 to 1, and since when.
    slide: Option<(f32, Instant)>,
}

/// A slide begins and ends softly.
fn ease(part: f32) -> f32 {
    part * part * (3. - 2. * part)
}

impl CommandDrawerState {
    /// How much of a slide's time from the strip to the open drawer is past.
    fn part(&self) -> f32 {
        self.slide.map_or(f32::from(self.shown), |(part, _)| part)
    }

    /// Begin to slide open or shut from where it is.
    fn begin_slide(&mut self, shown: bool, now: Instant) {
        let from = self.part();
        self.shown = shown;
        self.slide = Some((from, now));
    }

    /// Move a slide on, which takes `whole` from one end to the other.
    fn advance_slide(&mut self, now: Instant, whole: Duration) {
        let Some((part, since)) = self.slide else {
            return;
        };
        let gone = now.saturating_duration_since(since).as_secs_f32() / whole.as_secs_f32();
        let (part, there) = if self.shown {
            (part + gone, part + gone >= 1.)
        } else {
            (part - gone, part - gone <= 0.)
        };
        // Without any time to take, it is there as well.
        self.slide = (!there && !whole.is_zero()).then_some((part, now));
    }

    /// How much of the way from the strip to the open drawer it has gone.
    fn way(&self) -> f32 {
        ease(self.part())
    }

    /// The columns of its pane between those of the strip and those of the
    /// open drawer. One comes or goes as soon as a slide begins, which tells
    /// the program.
    fn cols_between(&self, strip: usize, open: usize) -> usize {
        let cols = strip as f32 + (open as f32 - strip as f32) * self.way();
        let cols = cols.floor() as usize;
        match self.slide {
            Some(_) if self.shown => cols.max(strip + 1).min(open),
            Some(_) => cols.min(open.saturating_sub(1)).max(strip),
            None => cols,
        }
    }

    pub fn pane(&self) -> Option<&Arc<dyn Pane>> {
        self.pane.as_ref()
    }

    #[cfg(target_os = "macos")]
    pub(super) fn is_starting(&self) -> bool {
        self.starting
    }

    /// The strip's command starts with every window. The drawer's is lost with
    /// this one if there is no strip, or while the drawer is shown and in use.
    #[cfg(target_os = "macos")]
    pub(super) fn is_lost_with_window(&self, has_strip: bool) -> bool {
        self.pane.is_some() && (self.shown || !has_strip)
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(super) fn holding(pane: Arc<dyn Pane>, shown: bool) -> Self {
        Self {
            pane: Some(pane),
            shown,
            ..Default::default()
        }
    }

    /// True if the pane was started for the strip and `configured`, the
    /// command that the config now has for it, is another or none. An open
    /// drawer is in use, and stays.
    fn is_outdated_strip(&self, configured: Option<&SpawnCommand>) -> bool {
        !self.shown && self.strip_command.is_some() && self.strip_command.as_ref() != configured
    }
}

/// True if the command ended and its pane is not yet removed, or if it could
/// not be started: of local panes, only that one, which holds the reason, has
/// an exit behavior of its own.
fn has_ended(pane: &Arc<dyn Pane>) -> bool {
    pane.is_dead() || pane.exit_behavior().is_some()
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
    covers_earlier(
        panes.iter().map(|p| [p.left, p.top, p.width, p.height]),
        index,
    )
}

/// The same for the left, top, width and height of each pane alone.
pub(crate) fn covers_earlier(cells: impl Iterator<Item = [usize; 4]>, index: usize) -> bool {
    let cells: Vec<_> = cells.take(index + 1).collect();
    let Some(([left, top, width, height], below)) = cells.split_last() else {
        return false;
    };
    below
        .iter()
        .any(|[l, t, w, h]| *left < l + w && *l < left + width && *top < t + h && *t < top + height)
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

    /// True for the drawer's pane while its width changes from step to step.
    pub(super) fn is_command_drawer_sliding(&self, pane_id: PaneId) -> bool {
        self.command_drawer.slide.is_some() && self.is_command_drawer_pane(pane_id)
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

    /// True for the strip's pane: a press on it moves no focus.
    #[cfg(target_os = "macos")]
    pub(crate) fn is_strip_pane(&self, owner: &std::sync::Weak<dyn Pane>) -> bool {
        self.command_drawer_in_strip()
            .zip(owner.upgrade())
            .is_some_and(|(strip, owner)| strip.pane_id() == owner.pane_id())
    }

    /// The drawer's pane while it is in the strip, or slides shut to it. One
    /// whose command has ended is not shown there.
    pub(super) fn command_drawer_in_strip(&self) -> Option<Arc<dyn Pane>> {
        if self.command_drawer.shown || self.config.command_drawer_strip.is_none() {
            return None;
        }
        let pane = self.command_drawer.pane.clone()?;
        (!has_ended(&pane)).then_some(pane)
    }

    /// How far the drawer's first column is to the left of the tab area's:
    /// the room the strip takes, or nothing without one.
    pub(super) fn command_drawer_offset(&self) -> f32 {
        command_drawer_strip_width(
            &self.config,
            DimensionContext {
                dpi: self.dimensions.dpi as f32,
                pixel_max: self.terminal_size.pixel_width as f32,
                pixel_cell: self.render_metrics.cell_size.width as f32,
            },
        )
    }

    /// The columns the drawer can cover: those of the tab area, and those
    /// that fit in the strip's room.
    pub(super) fn command_drawer_area(&self) -> TerminalSize {
        let cell = self.render_metrics.cell_size.width as usize;
        let more = self.command_drawer_offset() as usize / cell.max(1);
        TerminalSize {
            cols: self.terminal_size.cols + more,
            pixel_width: self.terminal_size.pixel_width + more * cell,
            ..self.terminal_size
        }
    }

    fn command_drawer_size(&self) -> TerminalSize {
        let area = self.command_drawer_area();
        let open = drawer_size(area, self.command_drawer.cols);
        match &self.config.command_drawer_strip {
            Some(strip) => {
                let strip = drawer_size(area, strip.cols).cols;
                drawer_size(area, self.command_drawer.cols_between(strip, open.cols))
            }
            None => open,
        }
    }

    /// The x coordinate where the drawer ends now, open, in the strip or on
    /// the way between them.
    fn command_drawer_edge(&self) -> f32 {
        let area = self.command_drawer_area();
        let open = drawer_size(area, self.command_drawer.cols);
        let open = if open.cols >= area.cols {
            // It is painted through the padding at the right as well.
            self.dimensions.pixel_width as f32
        } else {
            self.command_drawer_left()
                + open.pixel_width as f32
                + self.render_metrics.cell_size.width as f32 / 2.
        };
        if self.config.command_drawer_strip.is_none() {
            return open;
        }
        let strip = self.command_drawer_strip_right_edge();
        strip + (open - strip) * self.command_drawer.way()
    }

    /// The x coordinate of the drawer's first column.
    fn command_drawer_left(&self) -> f32 {
        self.get_os_border().left.get() as f32 + self.padding_left_top().0
            - self.command_drawer_offset()
    }

    /// The panes to draw: those of the tab, and the drawer's after them while
    /// it is in view. When the drawer is shown it is the one active pane; in
    /// the strip it is not active.
    pub(super) fn with_command_drawer(
        &self,
        mut panes: Vec<PositionedPane>,
    ) -> Vec<PositionedPane> {
        let on_top = self.command_drawer_on_top();
        let is_active = on_top.is_some();
        if let Some(pane) = on_top.or_else(|| self.command_drawer_in_strip()) {
            if is_active {
                for pos in &mut panes {
                    pos.is_active = false;
                }
            }
            let size = self.command_drawer_size();
            // The ground of a pane reaches half a cell beyond its columns.
            let ends = self.command_drawer_edge()
                - self.command_drawer_left()
                - self.render_metrics.cell_size.width as f32 / 2.;
            panes.push(PositionedPane {
                index: panes.iter().map(|pos| pos.index + 1).max().unwrap_or(0),
                is_active,
                is_zoomed: false,
                left: 0,
                top: 0,
                width: size.cols,
                height: size.rows,
                pixel_width: ends.max(0.).ceil() as usize,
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
            pane.resize(self.command_drawer_size()).ok();
        }
    }

    /// Show the drawer, or hide it if it is shown. With no live drawer, start
    /// its command and show it.
    pub(super) fn toggle_command_drawer(&mut self, drawer: &CommandDrawer) {
        if let Some(pane) = self.command_drawer.pane.clone() {
            let show = !self.command_drawer.shown;
            // A pane whose command has ended is closed by a toggle that hides
            // it, and the command is started again by one that shows it.
            if !has_ended(&pane) || !show {
                if has_ended(&pane) {
                    self.close_command_drawer();
                } else {
                    self.command_drawer.cols = drawer.cols;
                    self.slide_command_drawer(show);
                }
                if show {
                    self.hide_command_overlay();
                }
                self.command_drawer_changed();
                return;
            }
            self.close_command_drawer();
        }
        self.command_drawer.cols = drawer.cols;
        self.command_drawer.show_when_started = true;
        self.start_command_drawer(drawer.command.clone());
    }

    fn configured_strip_command(&self) -> Option<&SpawnCommand> {
        self.config
            .command_drawer_strip
            .as_ref()
            .map(|strip| &strip.command)
    }

    /// Bring a closed drawer in line with the config: end a strip's command
    /// that it no longer asks for, and start its own unless the drawer has a
    /// live pane. A command is not started again by itself when it ends: one
    /// that fails at once would then be started without end. The next toggle,
    /// or a reload of the config, starts it.
    pub(super) fn start_command_drawer_strip(&mut self) {
        if self.command_drawer.shown || self.command_drawer.starting {
            return;
        }
        let command = self.configured_strip_command().cloned();
        if let Some(pane) = &self.command_drawer.pane {
            if !has_ended(pane) && !self.command_drawer.is_outdated_strip(command.as_ref()) {
                return;
            }
            self.close_command_drawer();
        }
        if let Some(command) = command {
            self.command_drawer.show_when_started = false;
            self.start_command_drawer(command);
        }
    }

    fn start_command_drawer(&mut self, command: SpawnCommand) {
        if self.command_drawer.starting {
            return;
        }
        let window = match self.window.clone() {
            Some(window) => window,
            None => return,
        };
        self.command_drawer.starting = true;
        let mut spawn = command.clone();
        let mux_window_id = self.mux_window_id;
        if self.config.command_drawer_strip.is_some() {
            // Its pane is in no window, so the mux could not tell it.
            spawn
                .set_environment_variables
                .insert("WEZTERM_WINDOW".to_string(), mux_window_id.to_string());
        }
        let size = self.command_drawer_size();
        let term_config = Arc::new(TermConfig::with_config(self.config.clone()));
        promise::spawn::spawn(async move {
            let started = start_command(spawn, size, term_config)
                .await
                .map(StartedPane::new);
            window.notify(TermWindowNotif::Apply(Box::new(move |tw| {
                tw.command_drawer.starting = false;
                match started {
                    // The command was told of a window that is no longer the
                    // one shown here.
                    Ok(_)
                        if tw.mux_window_id != mux_window_id
                            && tw.config.command_drawer_strip.is_some() =>
                    {
                        tw.start_command_drawer(command)
                    }
                    Ok(pane) => {
                        let pane = pane.take();
                        if !tw.command_drawer.show_when_started && has_ended(&pane) {
                            log::error!(
                                "command_drawer_strip: {:?} did not start, or ended at once",
                                command.args
                            );
                        }
                        tw.command_drawer.pane = Some(pane);
                        tw.command_drawer.strip_command = (!tw.command_drawer.show_when_started
                            || tw.configured_strip_command() == Some(&command))
                        .then_some(command);
                        if tw.command_drawer.show_when_started {
                            tw.hide_command_overlay();
                            tw.command_drawer.shown = true;
                        }
                        // The window may have changed size while it started,
                        // and the config the strip.
                        tw.resize_command_drawer();
                        if tw
                            .command_drawer
                            .is_outdated_strip(tw.configured_strip_command())
                        {
                            tw.start_command_drawer_strip();
                        }
                        tw.command_drawer_changed();
                    }
                    Err(err) => log::error!("command drawer: {:#}", err),
                }
            })));
        })
        .detach();
    }

    /// Hide the drawer, leaving its command running.
    pub(super) fn hide_command_drawer(&mut self) {
        if self.command_drawer.shown {
            self.slide_command_drawer(false);
            self.command_drawer_changed();
        }
    }

    fn command_drawer_slide_time(&self) -> Duration {
        let strip = self.config.command_drawer_strip.as_ref();
        Duration::from_millis(strip.map_or(0, |strip| strip.slide_ms))
    }

    /// Show or hide the drawer. Its width gets there at once, or by and by if
    /// there is a time for that.
    fn slide_command_drawer(&mut self, shown: bool) {
        let slides = self.command_drawer.slide.is_some();
        self.command_drawer.begin_slide(shown, Instant::now());
        if self.command_drawer_slide_time().is_zero() {
            self.command_drawer.slide = None;
        } else if !slides {
            self.schedule_command_drawer_step();
        }
        self.resize_command_drawer();
    }

    fn schedule_command_drawer_step(&self) {
        let Some(window) = self.window.clone() else {
            return;
        };
        let step = Duration::from_secs_f64(1. / self.config.max_fps.max(1) as f64);
        promise::spawn::spawn(async move {
            smol::Timer::after(step).await;
            window.notify(TermWindowNotif::Apply(Box::new(|tw| {
                if tw.command_drawer.slide.is_none() {
                    return;
                }
                let whole = tw.command_drawer_slide_time();
                tw.command_drawer.advance_slide(Instant::now(), whole);
                tw.resize_command_drawer();
                if let Some(window) = tw.window.as_ref() {
                    window.invalidate();
                }
                if tw.command_drawer.slide.is_some() {
                    tw.schedule_command_drawer_step();
                }
            })));
        })
        .detach();
    }

    /// The window now shows another mux window. The strip's command is told
    /// at its start which one it belongs to, so it is started again.
    pub(super) fn command_drawer_window_changed(&mut self) {
        self.hide_command_drawer();
        if self.config.command_drawer_strip.is_some() {
            self.close_command_drawer();
            self.start_command_drawer_strip();
        }
    }

    /// If the drawer has the keyboard, end it and return true: a close action
    /// then closes it, not the pane beside it. The strip gets a new one.
    pub(super) fn close_command_drawer_on_top(&mut self) -> bool {
        if self.command_drawer_on_top().is_none() {
            return false;
        }
        self.close_command_drawer();
        self.start_command_drawer_strip();
        self.command_drawer_changed();
        true
    }

    /// Hide the drawer and end its command.
    pub(super) fn close_command_drawer(&mut self) {
        self.command_drawer.shown = false;
        self.command_drawer.slide = None;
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
            self.command_drawer.slide = None;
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
        Some(self.command_drawer_edge())
    }

    /// The x coordinate where the strip ends: half way through the padding
    /// between it and the tab area.
    pub(super) fn command_drawer_strip_right_edge(&self) -> f32 {
        let strip = self.config.command_drawer_strip.as_ref();
        let cols = strip.map_or(0, |strip| strip.cols);
        let cells = drawer_size(self.command_drawer_area(), cols).pixel_width as f32;
        let offset = self.command_drawer_offset();
        self.command_drawer_left() + offset - ((offset - cells) / 2.).max(0.)
    }

    /// The drawer's pane if a mouse event is for the strip: it is over the
    /// strip, or it belongs to a press that was.
    pub(super) fn command_drawer_strip_at(&self, event: &MouseEvent) -> Option<Arc<dyn Pane>> {
        let pane = self.command_drawer_in_strip()?;
        let inside = match self.current_mouse_capture {
            Some(MouseCapture::TerminalPane { ref owner }) => owner
                .upgrade()
                .is_some_and(|owner| owner.pane_id() == pane.pane_id()),
            Some(MouseCapture::UI) => false,
            None => {
                let bar = if self.show_tab_bar {
                    self.tab_bar_pixel_height().unwrap_or(0.)
                } else {
                    0.
                };
                let height = self.dimensions.pixel_height as f32;
                let rows = if self.config.tab_bar_at_bottom {
                    0. ..height - bar
                } else {
                    bar..height
                };
                event.coords.x >= 0
                    && (event.coords.x as f32) < self.command_drawer_edge()
                    && rows.contains(&(event.coords.y as f32))
            }
        };
        inside.then_some(pane)
    }

    /// True if a mouse event's column counts from the drawer's first one: the
    /// event is for the strip, or the drawer is shown and is under the event
    /// or had the press it belongs to.
    pub(super) fn is_for_command_drawer(&self, event: &MouseEvent) -> bool {
        match (self.command_drawer_on_top(), &self.current_mouse_capture) {
            (Some(pane), Some(MouseCapture::TerminalPane { owner })) => owner
                .upgrade()
                .is_some_and(|owner| owner.pane_id() == pane.pane_id()),
            (Some(_), _) => self
                .command_drawer_right_edge()
                .is_some_and(|edge| (event.coords.x as f32) < edge),
            (None, _) => self.command_drawer_strip_at(event).is_some(),
        }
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
    fn a_strip_is_outdated_once_the_config_asks_for_another() {
        let command = |arg: &str| SpawnCommand {
            args: Some(vec![arg.to_string()]),
            ..Default::default()
        };
        let (a, b) = (command("a"), command("b"));
        let running = |strip_command: Option<&SpawnCommand>, shown| CommandDrawerState {
            strip_command: strip_command.cloned(),
            shown,
            ..Default::default()
        };
        assert!(!running(Some(&a), false).is_outdated_strip(Some(&a)));
        assert!(running(Some(&a), false).is_outdated_strip(Some(&b)));
        assert!(running(Some(&a), false).is_outdated_strip(None));
        assert!(
            !running(Some(&a), true).is_outdated_strip(Some(&b)),
            "in use"
        );
        // A key started this one, and it may have work in it.
        assert!(!running(None, false).is_outdated_strip(Some(&b)));
    }

    #[test]
    fn a_slide_goes_from_one_width_to_the_other_and_back_from_where_it_is() {
        let whole = Duration::from_millis(500);
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        let mut drawer = CommandDrawerState::default();
        let cols = |drawer: &CommandDrawerState| drawer.cols_between(5, 42);
        assert_eq!((cols(&drawer), drawer.way()), (5, 0.));

        // The program learns at once that it opens, the edge has not moved.
        drawer.begin_slide(true, start);
        assert_eq!((cols(&drawer), drawer.way()), (6, 0.));
        let mut seen = vec![cols(&drawer)];
        for ms in (10..250).step_by(10) {
            drawer.advance_slide(after(ms), whole);
            seen.push(cols(&drawer));
        }
        assert!(seen.windows(2).all(|two| two[0] <= two[1]), "{seen:?}");
        drawer.advance_slide(after(250), whole);
        assert!((drawer.way() - 0.5).abs() < 1e-3);
        assert_eq!(cols(&drawer), 23);

        // Closed half way, it takes half the time and jumps nowhere.
        let was = drawer.way();
        drawer.begin_slide(false, after(250));
        assert_eq!(drawer.way(), was);
        assert_eq!(cols(&drawer), 23);
        drawer.advance_slide(after(490), whole);
        assert!(drawer.slide.is_some());
        drawer.advance_slide(after(510), whole);
        assert!(drawer.slide.is_none());
        assert_eq!((cols(&drawer), drawer.way()), (5, 0.));

        drawer.shown = true;
        assert_eq!((cols(&drawer), drawer.way()), (42, 1.));
        drawer.begin_slide(false, start);
        assert_eq!((cols(&drawer), drawer.way()), (41, 1.));

        // A config that no longer has a time for it ends it.
        drawer.advance_slide(after(10), Duration::ZERO);
        assert_eq!((cols(&drawer), drawer.way()), (5, 0.));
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
