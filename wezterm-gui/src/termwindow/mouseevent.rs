use crate::tabbar::TabBarItem;
use crate::termwindow::tabgrouppopup::{press_on_popup, PressOnPopup};
use crate::termwindow::{
    GuiWin, MouseCapture, PositionedSplit, ScrollHit, TermWindowNotif, UIItem, UIItemType, TMB,
};
use ::window::{
    CursorIcon, MouseButtons as WMB, MouseEvent, MouseEventKind as WMEK, MousePress,
    WindowDecorations, WindowOps, WindowState,
};
use config::keyassignment::{KeyAssignment, MouseEventTrigger, SpawnTabDomain};
use config::MouseEventAltScreen;
use mux::pane::{Pane, WithPaneLines};
use mux::tab::{PositionedPane, SplitDirection};
use mux::Mux;
use mux_lua::MuxPane;
use std::convert::TryInto;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use termwiz::hyperlink::Hyperlink;
use termwiz::surface::Line;
use wezterm_dynamic::ToDynamic;
use wezterm_term::input::{MouseButton, MouseEventKind as TMEK};
use wezterm_term::{ClickPosition, LastMouseClick, StableRowIndex};

impl super::TermWindow {
    pub(crate) fn resolve_ui_item(&self, event: &MouseEvent) -> Option<UIItem> {
        let x = event.coords.x;
        let y = event.coords.y;
        // The drawer covers the splits beneath it.
        let covered = self.is_for_command_drawer(event);
        self.ui_items
            .iter()
            .rev()
            .find(|item| {
                item.hit_test(x, y) && !(covered && matches!(item.item_type, UIItemType::Split(_)))
            })
            .cloned()
    }

    // A press can close its panel or activate another tab. Its release
    // must still end local capture without clicking through to a new target.
    pub(crate) fn finish_mouse_release(&mut self, press: &MousePress) -> bool {
        self.current_mouse_capture = None;
        self.current_mouse_buttons.retain(|p| p != press);
        #[cfg(target_os = "macos")]
        self.reported_buttons
            .retain(|(_, event)| event.button != mouse_press_to_tmb(press));
        if self.popup_dismiss_press == Some(*press) {
            // The press that closed a tab group popup went no further,
            // and neither does its release.
            self.popup_dismiss_press = None;
            return true;
        }
        if self.take_command_drawer_release(press) {
            return true;
        }
        if self.picker_dismiss_press.as_ref() == Some(press) {
            self.picker_dismiss_press = None;
            return true;
        }
        if press == &MousePress::Left && self.window_drag_position.take().is_some() {
            // Completed a window drag
            return true;
        }
        if press == &MousePress::Left && self.dragging.take().is_some() {
            // Completed a drag
            return true;
        }
        false
    }

    fn leave_ui_item(&mut self, item: &UIItem) {
        match item.item_type {
            UIItemType::TabBar(_)
            | UIItemType::TabGroupPopup(_)
            | UIItemType::CloseTab(_)
            | UIItemType::AboveScrollThumb
            | UIItemType::BelowScrollThumb
            | UIItemType::ScrollThumb
            | UIItemType::Split(_)
            | UIItemType::PickerScrim
            | UIItemType::PickerModal
            | UIItemType::PickerRow(_)
            | UIItemType::CardGridScrim
            | UIItemType::CardGridModal
            | UIItemType::CardGridFilter
            | UIItemType::CardGridCard(_)
            | UIItemType::CardGridCardAction(_)
            | UIItemType::CardGridHeaderAction(_)
            | UIItemType::CardGridDockItem(_)
            | UIItemType::CardGridPageNav(_) => {}
        }
    }

    fn enter_ui_item(&mut self, item: &UIItem) {
        match item.item_type {
            UIItemType::TabBar(_) => {}
            UIItemType::TabGroupPopup(_)
            | UIItemType::CloseTab(_)
            | UIItemType::AboveScrollThumb
            | UIItemType::BelowScrollThumb
            | UIItemType::ScrollThumb
            | UIItemType::Split(_)
            | UIItemType::PickerScrim
            | UIItemType::PickerModal
            | UIItemType::PickerRow(_)
            | UIItemType::CardGridScrim
            | UIItemType::CardGridModal
            | UIItemType::CardGridFilter
            | UIItemType::CardGridCard(_)
            | UIItemType::CardGridCardAction(_)
            | UIItemType::CardGridHeaderAction(_)
            | UIItemType::CardGridDockItem(_)
            | UIItemType::CardGridPageNav(_) => {}
        }
    }

    pub(crate) fn focus_pointer_split(&self, index: usize) {
        if let Some(tab) = Mux::get().get_active_tab_for_window(self.mux_window_id) {
            // The drawer has an index that belongs to no pane of the tab, and
            // the tab stores whatever it is given.
            if self.command_drawer_on_top().is_none()
                && tab.iter_panes().iter().any(|pos| pos.index == index)
            {
                tab.set_active_idx(index);
            }
        }
    }

    /// Location relative to terminal content, before rounding for text selection.
    pub(super) fn content_pixels(&self, event: &MouseEvent) -> (isize, isize) {
        let border = self.get_os_border();

        let first_line_offset = if self.show_tab_bar && !self.config.tab_bar_at_bottom {
            self.tab_bar_pixel_height().unwrap_or(0.) as isize
        } else {
            0
        } + border.top.get() as isize;

        let (mut padding_left, padding_top) = self.padding_left_top();

        // The drawer's columns start where the strip's do.
        if self.is_for_command_drawer(event) {
            padding_left -= self.command_drawer_offset();
        }

        (
            event.coords.x - (padding_left + border.left.get() as f32) as isize,
            event.coords.y - padding_top as isize - first_line_offset,
        )
    }

    /// The panes that `content_pixels` can place an event in: the drawer's
    /// alone if the event is for it, and otherwise all but that one, whose
    /// columns are counted from another place.
    pub(super) fn panes_for_pointer(&self, for_drawer: bool) -> Vec<PositionedPane> {
        let mut panes = self.get_panes_to_render();
        let drawer = self
            .command_drawer_on_top()
            .or_else(|| self.command_drawer_in_strip());
        if let Some(drawer) = drawer {
            panes.retain(|pos| (pos.pane.pane_id() == drawer.pane_id()) == for_drawer);
        }
        panes
    }

    fn mouse_position(
        &self,
        event: &MouseEvent,
        pane: &Arc<dyn Pane>,
    ) -> (ClickPosition, Option<PositionedPane>) {
        let (px, py) = self.content_pixels(event);
        let y = (py.max(0) / self.render_metrics.cell_size.height) as i64;
        let x = px.max(0) as f32 / self.render_metrics.cell_size.width as f32;
        // A click can activate another split. Its mouse mode determines
        // whether to round for selection or report the exact cell.
        let follows_pointer = matches!(event.kind, WMEK::Press(_) | WMEK::VertWheel(_))
            || (event.kind == WMEK::Move && self.config.pane_focus_follows_mouse);
        let destination = if follows_pointer && self.current_mouse_capture.is_none() {
            self.pane_at_cell(self.is_for_command_drawer(event), x as usize, y)
        } else {
            None
        };
        let x = mouse_column(
            x,
            destination
                .as_ref()
                .map_or(pane, |p| &p.pane)
                .is_mouse_grabbed(),
        );

        let mut y_pixel_offset = py;
        if y > 0 {
            y_pixel_offset = y_pixel_offset.max(0) % self.render_metrics.cell_size.height;
        }

        let mut x_pixel_offset = px;
        if x > 0 {
            x_pixel_offset = x_pixel_offset.max(0) % self.render_metrics.cell_size.width;
        }

        (
            ClickPosition {
                column: x,
                row: y,
                x_pixel_offset,
                y_pixel_offset,
            },
            destination,
        )
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn pointer_cell(
        &self,
        event: &MouseEvent,
        prior: Option<&std::sync::Weak<dyn Pane>>,
    ) -> Option<super::scene::PointerCell> {
        let pane = self
            .command_drawer_strip_at(event)
            .or_else(|| prior.and_then(|p| p.upgrade()))
            .or_else(|| self.get_active_pane_or_overlay())?;
        let (position, destination) = self.mouse_position(event, &pane);
        let for_drawer = self.is_for_command_drawer(event);
        let pos =
            destination.or_else(|| self.pane_at_cell(for_drawer, position.column, position.row))?;
        let column = position.column.saturating_sub(pos.left);
        let row = (position.row as usize).saturating_sub(pos.top);
        Some(super::scene::PointerCell {
            index: pos.index,
            column,
            row,
            reporting: pos.pane.is_mouse_grabbed(),
        })
    }

    // A stale hit cannot run the action under the new pointer. If the
    // application already got down, finish its gesture directly instead.
    #[cfg(target_os = "macos")]
    pub(crate) fn discard_pointer(&mut self, event: &MouseEvent) {
        let WMEK::Release(button) = &event.kind else {
            return;
        };
        self.release_reported_button(button, event);
        self.finish_mouse_release(button);
    }

    // Pair a delivered press before local release bindings can consume
    // the event. The terminal also clears its button state when reporting
    // was switched off after the press.
    #[cfg(target_os = "macos")]
    fn release_reported_button(
        &self,
        button: &MousePress,
        event: &MouseEvent,
    ) -> Option<&std::sync::Weak<dyn Pane>> {
        let (owner, mut up) = self
            .reported_buttons
            .iter()
            .find_map(|(owner, last)| Some((owner, captured_release(*last, button)?)))?;
        let Some(pane) = owner.upgrade() else {
            return Some(owner);
        };
        up.modifiers = event.modifiers;
        let (position, _) = self.mouse_position(event, &pane);
        if let Some(pos) = self
            .pane_at_cell(
                self.is_for_command_drawer(event),
                position.column,
                position.row,
            )
            .filter(|pos| Arc::ptr_eq(&pane, &pos.pane))
        {
            up.x = position.column.saturating_sub(pos.left);
            up.y = position.row.saturating_sub(pos.top as i64);
            up.x_pixel_offset = position.x_pixel_offset;
            up.y_pixel_offset = position.y_pixel_offset;
        }
        if pane.mouse_event(up).is_err() {
            log::warn!("Could not release the original terminal button");
        }
        Some(owner)
    }

    pub fn mouse_event_impl(&mut self, event: MouseEvent, context: &dyn WindowOps) {
        log::trace!("{:?}", event);
        let pane = match self.get_active_pane_or_overlay() {
            Some(pane) => pane,
            None => {
                #[cfg(target_os = "macos")]
                self.discard_pointer(&event);
                return;
            }
        };

        self.current_mouse_event.replace(event.clone());

        // The strip takes the events over it and leaves the keyboard where it is.
        let pane = self.command_drawer_strip_at(&event).unwrap_or(pane);
        // A release ends the capture that this depends on.
        let for_drawer = self.is_for_command_drawer(&event);
        let (position, destination) = self.mouse_position(&event, &pane);
        let ClickPosition {
            column: x,
            row: y,
            x_pixel_offset,
            y_pixel_offset,
        } = position;

        self.last_mouse_coords = (x, y);

        let mut capture_mouse = false;

        match event.kind {
            WMEK::Release(ref press) => {
                // A control or newly focused pane must not take the button
                // up from an application that received the button down.
                #[cfg(target_os = "macos")]
                if self
                    .release_reported_button(press, &event)
                    .is_some_and(|owner| {
                        self.focused.is_none()
                            || !owner.ptr_eq(&Arc::downgrade(&pane))
                            || self.resolve_ui_item(&event).is_some()
                    })
                {
                    self.finish_mouse_release(press);
                    context.invalidate();
                    return;
                }
                if self.finish_mouse_release(press) {
                    return;
                }
            }

            WMEK::Press(ref press) => {
                capture_mouse = true;
                self.forget_command_drawer_press();

                // Perform click counting
                let button = mouse_press_to_tmb(press);

                let click_position = ClickPosition {
                    column: x,
                    row: y,
                    x_pixel_offset,
                    y_pixel_offset,
                };

                let click = match self.last_mouse_click.take() {
                    None => LastMouseClick::new(button, click_position),
                    Some(click) => click.add(button, click_position),
                };
                self.last_mouse_click = Some(click);
                self.current_mouse_buttons.retain(|p| p != press);
                self.current_mouse_buttons.push(*press);
            }

            WMEK::Move => {
                if let Some(start) = self.window_drag_position.as_ref() {
                    // Dragging the window
                    // Compute the distance since the initial event
                    let delta_x = start.screen_coords.x - event.screen_coords.x;
                    let delta_y = start.screen_coords.y - event.screen_coords.y;

                    // Now compute a new window position.
                    // We don't have a direct way to get the position,
                    // but we can infer it by comparing the mouse coords
                    // with the screen coords in the initial event.
                    // This computes the original top_left position,
                    // and applies the total drag delta to it.
                    let top_left = ::window::ScreenPoint::new(
                        (start.screen_coords.x - start.coords.x) - delta_x,
                        (start.screen_coords.y - start.coords.y) - delta_y,
                    );
                    // and now tell the window to go there
                    context.set_window_position(top_left);
                    return;
                }

                if let Some((item, start_event)) = self.dragging.take() {
                    self.drag_ui_item(item, start_event, x, y, event, context);
                    return;
                }
            }
            _ => {}
        }

        let prior_ui_item = self.last_ui_item.clone();

        let ui_item = if matches!(self.current_mouse_capture, None | Some(MouseCapture::UI)) {
            let ui_item = self.resolve_ui_item(&event);

            match (self.last_ui_item.take(), &ui_item) {
                (Some(prior), Some(item)) => {
                    if prior != *item || !self.config.use_fancy_tab_bar {
                        self.leave_ui_item(&prior);
                        self.enter_ui_item(item);
                        context.invalidate();
                    }
                }
                (Some(prior), None) => {
                    self.leave_ui_item(&prior);
                    context.invalidate();
                }
                (None, Some(item)) => {
                    self.enter_ui_item(item);
                    context.invalidate();
                }
                (None, None) => {}
            }

            ui_item
        } else {
            None
        };

        // A press outside an open tab group popup closes it. In the tab bar it
        // then acts as it would with no popup, and a press on a group's item
        // toggles that group's popup instead; anywhere else it goes no
        // further, and neither does its release.
        if let WMEK::Press(press) = &event.kind {
            // A press while tab group hints are shown closes them, then acts
            // as it would without them.
            self.close_tab_group_hints();
            if let Some(open_tab) = self.open_popup_tab() {
                let toggles_open_expanded_group = self.config.tab_group_expand_active
                    && matches!(press, MousePress::Left)
                    && matches!(
                        ui_item.as_ref().map(|item| &item.item_type),
                        Some(UIItemType::TabBar(TabBarItem::Tab {
                            tab_idx,
                            active: true,
                        })) if self
                            .tab_bar
                            .folded_group_of(open_tab)
                            .map_or(false, |g| self.tab_bar.folded()[g].tabs.contains(tab_idx))
                    );
                let action = if toggles_open_expanded_group {
                    PressOnPopup::Keep
                } else {
                    press_on_popup(ui_item.as_ref().map(|item| &item.item_type))
                };
                match action {
                    PressOnPopup::Keep => {}
                    PressOnPopup::CloseAndAct => self.close_tab_group_popup(),
                    PressOnPopup::CloseOnly => {
                        self.close_tab_group_popup();
                        self.popup_dismiss_press = Some(*press);
                        // Nor does it count toward a double click.
                        self.last_mouse_click = None;
                        return;
                    }
                }
            }
            if self.has_picker_modal() || self.has_card_grid_modal() {
                if let Some(item) = &ui_item {
                    if matches!(
                        item.item_type,
                        UIItemType::TabBar(_) | UIItemType::CloseTab(_)
                    ) {
                        self.close_picker();
                        self.close_card_grid();
                    }
                }
            }
            if self.dismiss_command_drawer(
                *press,
                event.coords.x,
                ui_item.as_ref().map(|i| &i.item_type),
            ) {
                // Nor does it count toward a double click.
                self.last_mouse_click = None;
                return;
            }
        }

        if let Some(item) = ui_item.clone() {
            if capture_mouse {
                self.current_mouse_capture = Some(MouseCapture::UI);
            }
            self.mouse_event_ui_item(item, pane, y, event, context);
        } else if matches!(
            self.current_mouse_capture,
            None | Some(MouseCapture::TerminalPane { .. })
        ) {
            self.mouse_event_terminal(
                pane,
                destination,
                ClickPosition {
                    column: x,
                    row: y,
                    x_pixel_offset,
                    y_pixel_offset,
                },
                event,
                context,
                capture_mouse,
                for_drawer,
            );
        }

        // Fancy tab bar hover styling is painted from current_mouse_event via
        // Element::hover_colors, and moving over modals/popups or non-tab-bar
        // items in retro mode changes nothing in the tab bar.
        if should_rebuild_tab_bar_for_mouse_hover(
            self.config.use_fancy_tab_bar,
            prior_ui_item.as_ref().map(|item| &item.item_type),
            ui_item.as_ref().map(|item| &item.item_type),
        ) {
            self.update_title_post_status();
        }
    }

    pub fn mouse_leave_impl(&mut self, context: &dyn WindowOps) {
        self.current_mouse_event = None;
        if !self.config.use_fancy_tab_bar {
            self.update_title_post_status();
        }
        context.set_cursor(Some(CursorIcon::Default));
        context.invalidate();
    }

    fn drag_split(
        &mut self,
        mut item: UIItem,
        split: PositionedSplit,
        start_event: MouseEvent,
        x: usize,
        y: i64,
        context: &dyn WindowOps,
    ) {
        let mux = Mux::get();
        let tab = match mux.get_active_tab_for_window(self.mux_window_id) {
            Some(tab) => tab,
            None => return,
        };
        let delta = match split.direction {
            SplitDirection::Horizontal => (x as isize).saturating_sub(split.left as isize),
            SplitDirection::Vertical => (y as isize).saturating_sub(split.top as isize),
        };

        if delta != 0 {
            tab.resize_split_by(split.index, delta);
            if let Some(split) = tab.iter_splits().into_iter().nth(split.index) {
                item.item_type = UIItemType::Split(split);
                context.invalidate();
            }
        }
        self.dragging.replace((item, start_event));
    }

    fn drag_scroll_thumb(
        &mut self,
        item: UIItem,
        start_event: MouseEvent,
        event: MouseEvent,
        context: &dyn WindowOps,
    ) {
        let pane = match self.get_active_pane_or_overlay() {
            Some(pane) => pane,
            None => return,
        };

        let dims = pane.get_dimensions();
        let current_viewport = self.get_viewport(pane.pane_id());

        let tab_bar_height = if self.show_tab_bar {
            self.tab_bar_pixel_height().unwrap_or(0.)
        } else {
            0.
        };
        let (top_bar_height, bottom_bar_height) = if self.config.tab_bar_at_bottom {
            (0.0, tab_bar_height)
        } else {
            (tab_bar_height, 0.0)
        };

        let border = self.get_os_border();
        let y_offset = top_bar_height + border.top.get() as f32;

        let from_top = start_event.coords.y.saturating_sub(item.y as isize);
        let effective_thumb_top = event
            .coords
            .y
            .saturating_sub(y_offset as isize + from_top)
            .max(0) as usize;

        // Convert thumb top into a row index by reversing the math
        // in ScrollHit::thumb
        let row = ScrollHit::thumb_top_to_scroll_top(
            effective_thumb_top,
            &*pane,
            current_viewport,
            self.dimensions.pixel_height.saturating_sub(
                y_offset as usize + border.bottom.get() + bottom_bar_height as usize,
            ),
            self.min_scroll_bar_height() as usize,
        );
        self.set_viewport(pane.pane_id(), Some(row), dims);
        context.invalidate();
        self.dragging.replace((item, start_event));
    }

    fn drag_ui_item(
        &mut self,
        item: UIItem,
        start_event: MouseEvent,
        x: usize,
        y: i64,
        event: MouseEvent,
        context: &dyn WindowOps,
    ) {
        match item.item_type {
            UIItemType::Split(split) => {
                self.drag_split(item, split, start_event, x, y, context);
            }
            UIItemType::ScrollThumb => {
                self.drag_scroll_thumb(item, start_event, event, context);
            }
            _ => {
                log::error!("drag not implemented for {:?}", item);
            }
        }
    }

    fn mouse_event_ui_item(
        &mut self,
        mut item: UIItem,
        pane: Arc<dyn Pane>,
        _y: i64,
        event: MouseEvent,
        context: &dyn WindowOps,
    ) {
        // Resolve the object behind the visible label, including when a
        // later tab has already occupied its previous slot.
        if let UIItemType::TabBar(TabBarItem::Tab { tab_idx, .. }) | UIItemType::CloseTab(tab_idx) =
            &mut item.item_type
        {
            let target = self.displayed_tab_ids.get(*tab_idx).copied();
            let now = target.and_then(|id| {
                mux::Mux::get()
                    .get_window(self.mux_window_id)
                    .and_then(|window| window.get_tab_idx_for_id(id))
            });
            let Some(index) = now else {
                context.invalidate();
                return;
            };
            *tab_idx = index;
        }
        self.last_ui_item.replace(item.clone());
        match item.item_type {
            UIItemType::TabBar(item) => {
                self.mouse_event_tab_bar(item, event, context);
            }
            UIItemType::AboveScrollThumb => {
                self.mouse_event_above_scroll_thumb(item, pane, event, context);
            }
            UIItemType::ScrollThumb => {
                self.mouse_event_scroll_thumb(item, pane, event, context);
            }
            UIItemType::BelowScrollThumb => {
                self.mouse_event_below_scroll_thumb(item, pane, event, context);
            }
            UIItemType::Split(split) => {
                self.mouse_event_split(item, split, event, context);
            }
            UIItemType::CloseTab(idx) => {
                self.mouse_event_close_tab(idx, event, context);
            }
            UIItemType::TabGroupPopup(entry) => {
                match event.kind {
                    WMEK::Press(MousePress::Left) => {
                        if let Some(tab_idx) = entry {
                            self.pick_group_member(tab_idx);
                        }
                    }
                    WMEK::VertWheel(n) if n != 0 => {
                        if let Some(modal) = self.get_modal() {
                            if let Some(popup) =
                                modal.downcast_ref::<super::tabgrouppopup::TabGroupPopup>()
                            {
                                popup.scroll_by(if n < 0 { 1 } else { -1 }, self);
                            }
                        }
                    }
                    _ => {}
                }
                context.set_cursor(Some(CursorIcon::Default));
            }
            UIItemType::PickerScrim => {
                if let WMEK::Press(press) = &event.kind {
                    self.close_picker();
                    self.picker_dismiss_press = Some(*press);
                    self.last_mouse_click = None;
                }
                context.set_cursor(Some(CursorIcon::Default));
            }
            UIItemType::PickerModal => {
                if let WMEK::VertWheel(n) = event.kind {
                    if let Some(modal) = self.get_modal() {
                        if let Some(picker) = modal.downcast_ref::<super::picker::PickerModal>() {
                            picker.scroll_by(if n < 0 { 1 } else { -1 }, self);
                        }
                    }
                }
                context.set_cursor(Some(CursorIcon::Default));
            }
            UIItemType::PickerRow(hit) => {
                match event.kind {
                    WMEK::Press(MousePress::Left) => {
                        if let Some(modal) = self.get_modal() {
                            if let Some(picker) = modal.downcast_ref::<super::picker::PickerModal>()
                            {
                                picker.activate_display_row(hit, self);
                            }
                        }
                    }
                    WMEK::VertWheel(n) => {
                        if let Some(modal) = self.get_modal() {
                            if let Some(picker) = modal.downcast_ref::<super::picker::PickerModal>()
                            {
                                picker.scroll_by(if n < 0 { 1 } else { -1 }, self);
                            }
                        }
                    }
                    _ => {}
                }
                context.set_cursor(Some(CursorIcon::Default));
            }
            UIItemType::CardGridScrim => {
                if let WMEK::Press(press) = &event.kind {
                    self.close_card_grid();
                    self.picker_dismiss_press = Some(*press);
                    self.last_mouse_click = None;
                }
                context.set_cursor(Some(CursorIcon::Default));
            }
            UIItemType::CardGridModal => {
                if let WMEK::VertWheel(n) = event.kind {
                    self.with_card_grid_modal(|grid, tw| {
                        grid.step_page(if n < 0 { 1 } else { -1 }, tw)
                    });
                }
                context.set_cursor(Some(CursorIcon::Default));
            }
            UIItemType::CardGridFilter => {
                if let WMEK::Press(MousePress::Left) = event.kind {
                    self.with_card_grid_modal(|grid, tw| grid.focus_filter(tw));
                }
                context.set_cursor(Some(CursorIcon::Text));
            }
            UIItemType::CardGridCard(hit) => {
                match event.kind {
                    WMEK::Press(MousePress::Left) => {
                        self.with_card_grid_modal(|grid, tw| grid.activate_card(hit, tw));
                        self.swallow_closed_card_grid_release(MousePress::Left);
                    }
                    WMEK::VertWheel(n) => {
                        self.with_card_grid_modal(|grid, tw| {
                            grid.step_page(if n < 0 { 1 } else { -1 }, tw)
                        });
                    }
                    _ => {}
                }
                context.set_cursor(Some(CursorIcon::Default));
            }
            UIItemType::CardGridCardAction(hit) => {
                if let WMEK::Press(MousePress::Left) = event.kind {
                    self.with_card_grid_modal(|grid, tw| grid.activate_card_action(hit, tw));
                    self.swallow_closed_card_grid_release(MousePress::Left);
                }
                context.set_cursor(Some(CursorIcon::Default));
            }
            UIItemType::CardGridHeaderAction(idx) => {
                if let WMEK::Press(MousePress::Left) = event.kind {
                    self.with_card_grid_modal(|grid, tw| grid.activate_header_action(idx, tw));
                    self.swallow_closed_card_grid_release(MousePress::Left);
                }
                context.set_cursor(Some(CursorIcon::Default));
            }
            UIItemType::CardGridDockItem(idx) => {
                if let WMEK::Press(MousePress::Left) = event.kind {
                    self.with_card_grid_modal(|grid, tw| grid.activate_dock_item(idx, tw));
                    self.swallow_closed_card_grid_release(MousePress::Left);
                }
                context.set_cursor(Some(CursorIcon::Default));
            }
            UIItemType::CardGridPageNav(delta) => {
                if let WMEK::Press(MousePress::Left) = event.kind {
                    self.with_card_grid_modal(|grid, tw| grid.step_page(delta, tw));
                }
                context.set_cursor(Some(CursorIcon::Default));
            }
        }
    }

    fn with_card_grid_modal(
        &mut self,
        f: impl FnOnce(&super::card_grid::CardGridModal, &mut Self),
    ) {
        if let Some(modal) = self.get_modal() {
            if let Some(grid) = modal.downcast_ref::<super::card_grid::CardGridModal>() {
                f(grid, self);
            }
        }
    }

    /// Swallow the matching mouse release whenever a press inside CardGridModal
    /// closed the modal so the release cannot leak into the pane underneath.
    fn swallow_closed_card_grid_release(&mut self, press: MousePress) {
        if !self.has_card_grid_modal() {
            self.picker_dismiss_press = Some(press);
            self.last_mouse_click = None;
        }
    }

    pub fn mouse_event_close_tab(
        &mut self,
        idx: usize,
        event: MouseEvent,
        context: &dyn WindowOps,
    ) {
        match event.kind {
            WMEK::Press(MousePress::Left) => {
                log::debug!("Should close tab {}", idx);
                self.close_specific_tab(idx, true);
            }
            _ => {}
        }
        context.set_cursor(Some(CursorIcon::Default));
    }

    fn do_new_tab_button_click(&mut self, button: MousePress) {
        let pane = match self.get_active_pane_or_overlay() {
            Some(pane) => pane,
            None => return,
        };
        let action = match button {
            MousePress::Left => Some(KeyAssignment::SpawnTab(SpawnTabDomain::CurrentPaneDomain)),
            MousePress::Right => Some(KeyAssignment::ShowLauncher),
            MousePress::Middle => None,
        };

        async fn dispatch_new_tab_button(
            lua: Option<Rc<mlua::Lua>>,
            window: GuiWin,
            pane: MuxPane,
            button: MousePress,
            action: Option<KeyAssignment>,
        ) -> anyhow::Result<()> {
            let default_action = match lua {
                Some(lua) => {
                    let args = lua.pack_multi((
                        window.clone(),
                        pane,
                        format!("{button:?}"),
                        action.clone(),
                    ))?;
                    config::lua::emit_event(&lua, ("new-tab-button-click".to_string(), args))
                        .await
                        .map_err(|e| {
                            log::error!("while processing new-tab-button-click event: {:#}", e);
                            e
                        })?
                }
                None => true,
            };
            if let (true, Some(assignment)) = (default_action, action) {
                window.window.notify(TermWindowNotif::PerformAssignment {
                    pane_id: pane.0,
                    owner: None,
                    assignment,
                    tx: None,
                });
            }
            Ok(())
        }
        let window = GuiWin::new(self);
        let pane = MuxPane(pane.pane_id());
        promise::spawn::spawn(config::with_lua_config_on_main_thread(move |lua| {
            dispatch_new_tab_button(lua, window, pane, button, action)
        }))
        .detach();
    }

    pub fn mouse_event_tab_bar(
        &mut self,
        item: TabBarItem,
        event: MouseEvent,
        context: &dyn WindowOps,
    ) {
        if matches!(event.kind, WMEK::Press(MousePress::Left)) && !self.displayed_groups_match() {
            context.invalidate();
            return;
        }
        match event.kind {
            WMEK::Press(MousePress::Left) => match item {
                TabBarItem::Tab { tab_idx, active } => {
                    if active && self.config.tab_group_expand_active {
                        if let Some(group_idx) = self
                            .tab_bar
                            .folded()
                            .iter()
                            .position(|g| g.tabs.contains(&tab_idx))
                        {
                            self.click_tab_group_stub(group_idx, None);
                            return;
                        }
                    }
                    self.activate_tab(tab_idx as isize).ok();
                }
                TabBarItem::TabGroup { group_idx, .. } => {
                    self.click_tab_group(group_idx);
                }
                TabBarItem::CommandOverlay { .. } => {
                    if let Some(spawn) = self.config.command_overlay_tab.clone() {
                        self.toggle_command_overlay(&spawn);
                    }
                }
                TabBarItem::TabGroupStub {
                    group_idx,
                    scroll_to_end,
                } => {
                    self.click_tab_group_stub(group_idx, scroll_to_end);
                }
                TabBarItem::NewTabButton { .. } => {
                    self.do_new_tab_button_click(MousePress::Left);
                }
                TabBarItem::None | TabBarItem::LeftStatus(_) | TabBarItem::RightStatus(_) => {
                    let maximized = self
                        .window_state
                        .intersects(WindowState::MAXIMIZED | WindowState::FULL_SCREEN);
                    if let Some(ref window) = self.window {
                        if self.config.window_decorations
                            == WindowDecorations::INTEGRATED_BUTTONS | WindowDecorations::RESIZE
                        {
                            if self.last_mouse_click.as_ref().map(|c| c.streak) == Some(2) {
                                if maximized {
                                    window.restore();
                                } else {
                                    window.maximize();
                                }
                            }
                        }
                    }
                    // Potentially starting a drag by the tab bar
                    if !maximized {
                        self.window_drag_position.replace(event.clone());
                    }
                    context.request_drag_move();
                }
                TabBarItem::WindowButton(button) => {
                    use window::IntegratedTitleButton as Button;
                    if let Some(ref window) = self.window {
                        match button {
                            Button::Hide => window.hide(),
                            Button::Maximize => {
                                let maximized = self
                                    .window_state
                                    .intersects(WindowState::MAXIMIZED | WindowState::FULL_SCREEN);
                                if maximized {
                                    window.restore();
                                } else {
                                    window.maximize();
                                }
                            }
                            Button::Close => self.close_requested(&window.clone()),
                        }
                    }
                }
            },
            WMEK::Press(MousePress::Middle) => match item {
                TabBarItem::Tab { tab_idx, .. } => {
                    self.close_specific_tab(tab_idx, true);
                }
                TabBarItem::NewTabButton { .. } => {
                    self.do_new_tab_button_click(MousePress::Middle);
                }
                TabBarItem::TabGroup { .. }
                | TabBarItem::TabGroupStub { .. }
                | TabBarItem::CommandOverlay { .. }
                | TabBarItem::None
                | TabBarItem::LeftStatus(_)
                | TabBarItem::RightStatus(_)
                | TabBarItem::WindowButton(_) => {}
            },
            WMEK::Press(MousePress::Right) => match item {
                TabBarItem::Tab { .. }
                | TabBarItem::TabGroup { .. }
                | TabBarItem::TabGroupStub { .. } => {
                    self.show_tab_navigator();
                }
                TabBarItem::NewTabButton { .. } => {
                    self.do_new_tab_button_click(MousePress::Right);
                }
                TabBarItem::CommandOverlay { .. }
                | TabBarItem::None
                | TabBarItem::LeftStatus(_)
                | TabBarItem::RightStatus(_)
                | TabBarItem::WindowButton(_) => {}
            },
            WMEK::Move => match item {
                TabBarItem::None | TabBarItem::LeftStatus(_) | TabBarItem::RightStatus(_) => {
                    context.set_window_drag_position(event.screen_coords);
                }
                TabBarItem::WindowButton(window::IntegratedTitleButton::Maximize) => {
                    let item = self.last_ui_item.clone().unwrap();
                    let bounds: ::window::ScreenRect = euclid::rect(
                        item.x as isize - (event.coords.x as isize - event.screen_coords.x),
                        item.y as isize - (event.coords.y as isize - event.screen_coords.y),
                        item.width as isize,
                        item.height as isize,
                    );
                    context.set_maximize_button_position(bounds);
                }
                TabBarItem::WindowButton(_)
                | TabBarItem::Tab { .. }
                | TabBarItem::TabGroup { .. }
                | TabBarItem::TabGroupStub { .. }
                | TabBarItem::CommandOverlay { .. }
                | TabBarItem::NewTabButton { .. } => {}
            },
            WMEK::VertWheel(n) => {
                if self.config.mouse_wheel_scrolls_tabs {
                    self.activate_tab_relative(if n < 1 { 1 } else { -1 }, true)
                        .ok();
                }
            }
            _ => {}
        }
        context.set_cursor(Some(CursorIcon::Default));
    }

    pub fn mouse_event_above_scroll_thumb(
        &mut self,
        _item: UIItem,
        pane: Arc<dyn Pane>,
        event: MouseEvent,
        context: &dyn WindowOps,
    ) {
        if let WMEK::Press(MousePress::Left) = event.kind {
            let dims = pane.get_dimensions();
            let current_viewport = self.get_viewport(pane.pane_id());
            // Page up
            self.set_viewport(
                pane.pane_id(),
                Some(
                    current_viewport
                        .unwrap_or(dims.physical_top)
                        .saturating_sub(self.terminal_size.rows.try_into().unwrap()),
                ),
                dims,
            );
            context.invalidate();
        }
        context.set_cursor(Some(CursorIcon::Default));
    }

    pub fn mouse_event_below_scroll_thumb(
        &mut self,
        _item: UIItem,
        pane: Arc<dyn Pane>,
        event: MouseEvent,
        context: &dyn WindowOps,
    ) {
        if let WMEK::Press(MousePress::Left) = event.kind {
            let dims = pane.get_dimensions();
            let current_viewport = self.get_viewport(pane.pane_id());
            // Page down
            self.set_viewport(
                pane.pane_id(),
                Some(
                    current_viewport
                        .unwrap_or(dims.physical_top)
                        .saturating_add(self.terminal_size.rows.try_into().unwrap()),
                ),
                dims,
            );
            context.invalidate();
        }
        context.set_cursor(Some(CursorIcon::Default));
    }

    pub fn mouse_event_scroll_thumb(
        &mut self,
        item: UIItem,
        _pane: Arc<dyn Pane>,
        event: MouseEvent,
        context: &dyn WindowOps,
    ) {
        if let WMEK::Press(MousePress::Left) = event.kind {
            // Start a scroll drag
            // self.scroll_drag_start = Some(from_top);
            self.dragging = Some((item, event));
        }
        context.set_cursor(Some(CursorIcon::Default));
    }

    pub fn mouse_event_split(
        &mut self,
        item: UIItem,
        split: PositionedSplit,
        event: MouseEvent,
        context: &dyn WindowOps,
    ) {
        context.set_cursor(Some(match &split.direction {
            SplitDirection::Horizontal => CursorIcon::EwResize,
            SplitDirection::Vertical => CursorIcon::NsResize,
        }));

        if event.kind == WMEK::Press(MousePress::Left) {
            self.dragging.replace((item, event));
        }
    }

    fn pane_at_cell(&self, for_drawer: bool, column: usize, row: i64) -> Option<PositionedPane> {
        // The last pane that holds a cell is the one drawn on top there.
        self.panes_for_pointer(for_drawer)
            .into_iter()
            .rev()
            .find(|pos| {
                row >= pos.top as i64
                    && row <= (pos.top + pos.height) as i64
                    && column >= pos.left
                    && column <= pos.left + pos.width
            })
    }

    fn mouse_event_terminal(
        &mut self,
        mut pane: Arc<dyn Pane>,
        destination: Option<PositionedPane>,
        position: ClickPosition,
        event: MouseEvent,
        context: &dyn WindowOps,
        capture_mouse: bool,
        for_drawer: bool,
    ) {
        let mut is_click_to_focus_pane = false;

        let ClickPosition {
            mut column,
            mut row,
            mut x_pixel_offset,
            mut y_pixel_offset,
        } = position;

        let is_already_captured = matches!(
            self.current_mouse_capture,
            Some(MouseCapture::TerminalPane { .. })
        );

        let destination = destination.or_else(|| {
            if is_already_captured {
                self.get_panes_to_render()
                    .into_iter()
                    .find(|pos| pane.pane_id() == pos.pane.pane_id())
            } else {
                self.pane_at_cell(for_drawer, column, row)
            }
        });
        if let Some(pos) = destination {
            if !is_already_captured {
                if pane.pane_id() != pos.pane.pane_id() {
                    // We're over a pane that isn't active
                    match &event.kind {
                        WMEK::Press(_) => {
                            self.focus_pointer_split(pos.index);

                            pane = Arc::clone(&pos.pane);
                            is_click_to_focus_pane = true;
                        }
                        WMEK::Move if self.is_command_drawer_pane(pane.pane_id()) => {
                            // Its program would take the position for its own.
                            return;
                        }
                        WMEK::Move => {
                            if self.config.pane_focus_follows_mouse {
                                self.focus_pointer_split(pos.index);

                                pane = Arc::clone(&pos.pane);
                                context.invalidate();
                            }
                        }
                        WMEK::Release(_) | WMEK::HorzWheel(_) => {}
                        WMEK::VertWheel(_) => {
                            // Let wheel events route to the hovered pane,
                            // even if it doesn't have focus
                            pane = Arc::clone(&pos.pane);
                            context.invalidate();
                        }
                    }
                }
                column = column.saturating_sub(pos.left);
                row = row.saturating_sub(pos.top as i64);
            } else {
                column = column.saturating_sub(pos.left);
                row = row.saturating_sub(pos.top as i64).max(0);

                if position.column < pos.left {
                    x_pixel_offset -= self.render_metrics.cell_size.width
                        * (pos.left as isize - position.column as isize);
                }
                if position.row < pos.top as i64 {
                    y_pixel_offset -= self.render_metrics.cell_size.height
                        * (pos.top as isize - position.row as isize);
                }
            }
        }

        if capture_mouse {
            self.current_mouse_capture = Some(MouseCapture::TerminalPane {
                owner: Arc::downgrade(&pane),
            });
        }

        let is_focused = if let Some(focused) = self.focused.as_ref() {
            !self.config.swallow_mouse_click_on_window_focus
                || (focused.elapsed() > Duration::from_millis(200))
        } else {
            false
        };

        if self.focused.is_some() && !is_focused {
            if matches!(&event.kind, WMEK::Press(_))
                && self.config.swallow_mouse_click_on_window_focus
            {
                // Entering click to focus state
                self.is_click_to_focus_window = true;
                context.invalidate();
                log::trace!("enter click to focus");
                return;
            }
        }
        if self.is_click_to_focus_window && matches!(&event.kind, WMEK::Release(_)) {
            // Exiting click to focus state
            self.is_click_to_focus_window = false;
            context.invalidate();
            log::trace!("exit click to focus");
            return;
        }

        let allow_action = if self.is_click_to_focus_window || !is_focused {
            matches!(&event.kind, WMEK::VertWheel(_) | WMEK::HorzWheel(_))
        } else {
            true
        };

        log::trace!(
            "is_focused={} allow_action={} event={:?}",
            is_focused,
            allow_action,
            event
        );

        let dims = pane.get_dimensions();
        let stable_row = self
            .get_viewport(pane.pane_id())
            .unwrap_or(dims.physical_top)
            + row as StableRowIndex;

        self.pane_state(pane.pane_id())
            .mouse_terminal_coords
            .replace((
                ClickPosition {
                    column,
                    row,
                    x_pixel_offset,
                    y_pixel_offset,
                },
                stable_row,
            ));

        pane.apply_hyperlinks(stable_row..stable_row + 1, &self.config.hyperlink_rules);

        struct FindCurrentLink {
            current: Option<Arc<Hyperlink>>,
            stable_row: StableRowIndex,
            column: usize,
        }

        impl WithPaneLines for FindCurrentLink {
            fn with_lines_mut(&mut self, stable_top: StableRowIndex, lines: &mut [&mut Line]) {
                if stable_top == self.stable_row {
                    if let Some(line) = lines.get(0) {
                        if let Some(cell) = line.get_cell(self.column) {
                            self.current = cell.attrs().hyperlink().cloned();
                        }
                    }
                }
            }
        }

        let mut find_link = FindCurrentLink {
            current: None,
            stable_row,
            column,
        };
        pane.with_lines_mut(stable_row..stable_row + 1, &mut find_link);
        let new_highlight = find_link.current;

        match (self.current_highlight.as_ref(), new_highlight) {
            (Some(old_link), Some(new_link)) if Arc::ptr_eq(&old_link, &new_link) => {
                // Unchanged
            }
            (None, None) => {
                // Unchanged
            }
            (_, rhs) => {
                // We're hovering over a different URL, so invalidate and repaint
                // so that we render the underline correctly
                self.current_highlight = rhs;
                context.invalidate();
            }
        };

        let outside_window = event.coords.x < 0
            || event.coords.x as usize > self.dimensions.pixel_width
            || event.coords.y < 0
            || event.coords.y as usize > self.dimensions.pixel_height;

        context.set_cursor(Some(if self.current_highlight.is_some() {
            // When hovering over a hyperlink, show an appropriate
            // mouse cursor to give the cue that it is clickable
            CursorIcon::Pointer
        } else if pane.is_mouse_grabbed() || outside_window {
            CursorIcon::Default
        } else {
            CursorIcon::Text
        }));

        let event_trigger_type = match &event.kind {
            WMEK::Press(press) => {
                let press = mouse_press_to_tmb(press);
                match self.last_mouse_click.as_ref() {
                    Some(LastMouseClick { streak, button, .. }) if *button == press => {
                        Some(MouseEventTrigger::Down {
                            streak: *streak,
                            button: press,
                        })
                    }
                    _ => None,
                }
            }
            WMEK::Release(press) => {
                let press = mouse_press_to_tmb(press);
                match self.last_mouse_click.as_ref() {
                    Some(LastMouseClick { streak, button, .. }) if *button == press => {
                        Some(MouseEventTrigger::Up {
                            streak: *streak,
                            button: press,
                        })
                    }
                    _ => None,
                }
            }
            WMEK::Move => {
                if !self.current_mouse_buttons.is_empty() {
                    if let Some(LastMouseClick { streak, button, .. }) =
                        self.last_mouse_click.as_ref()
                    {
                        if Some(*button)
                            == self.current_mouse_buttons.last().map(mouse_press_to_tmb)
                        {
                            Some(MouseEventTrigger::Drag {
                                streak: *streak,
                                button: *button,
                            })
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            WMEK::VertWheel(amount) => Some(match *amount {
                0 => return,
                1.. => MouseEventTrigger::Down {
                    streak: 1,
                    button: MouseButton::WheelUp(*amount as usize),
                },
                _ => MouseEventTrigger::Down {
                    streak: 1,
                    button: MouseButton::WheelDown(-amount as usize),
                },
            }),
            WMEK::HorzWheel(amount) => Some(match *amount {
                0 => return,
                1.. => MouseEventTrigger::Down {
                    streak: 1,
                    button: MouseButton::WheelLeft(*amount as usize),
                },
                _ => MouseEventTrigger::Down {
                    streak: 1,
                    button: MouseButton::WheelRight(-amount as usize),
                },
            }),
        };

        if allow_action {
            if let Some(mut event_trigger_type) = event_trigger_type {
                self.current_event = Some(event_trigger_type.to_dynamic());
                let mut modifiers = event.modifiers;

                // Since we use shift to force assessing the mouse bindings, pretend
                // that shift is not one of the mods when the mouse is grabbed.
                let mut mouse_reporting = pane.is_mouse_grabbed();
                if mouse_reporting {
                    if modifiers.contains(self.config.bypass_mouse_reporting_modifiers) {
                        modifiers.remove(self.config.bypass_mouse_reporting_modifiers);
                        mouse_reporting = false;
                    }
                }

                if mouse_reporting {
                    // If they were scrolled back prior to launching an
                    // application that captures the mouse, then mouse based
                    // scrolling assignments won't have any effect.
                    // Ensure that we scroll to the bottom if they try to
                    // use the mouse so that things are less surprising
                    self.scroll_to_bottom(&pane);
                }

                // normalize delta and streak to make mouse assignment
                // easier to wrangle
                match event_trigger_type {
                    MouseEventTrigger::Down {
                        ref mut streak,
                        button:
                            MouseButton::WheelUp(ref mut delta)
                            | MouseButton::WheelDown(ref mut delta)
                            | MouseButton::WheelLeft(ref mut delta)
                            | MouseButton::WheelRight(ref mut delta),
                    }
                    | MouseEventTrigger::Up {
                        ref mut streak,
                        button:
                            MouseButton::WheelUp(ref mut delta)
                            | MouseButton::WheelDown(ref mut delta)
                            | MouseButton::WheelLeft(ref mut delta)
                            | MouseButton::WheelRight(ref mut delta),
                    }
                    | MouseEventTrigger::Drag {
                        ref mut streak,
                        button:
                            MouseButton::WheelUp(ref mut delta)
                            | MouseButton::WheelDown(ref mut delta)
                            | MouseButton::WheelLeft(ref mut delta)
                            | MouseButton::WheelRight(ref mut delta),
                    } => {
                        *streak = 1;
                        *delta = 1;
                    }
                    _ => {}
                };

                let mouse_mods = config::MouseEventTriggerMods {
                    mods: modifiers,
                    mouse_reporting,
                    alt_screen: if pane.is_alt_screen_active() {
                        MouseEventAltScreen::True
                    } else {
                        MouseEventAltScreen::False
                    },
                };

                if let Some(action) = self.input_map.lookup_mouse(event_trigger_type, mouse_mods) {
                    self.perform_key_assignment(&pane, &action).ok();
                    return;
                }
            }
        }

        let mouse_event = wezterm_term::MouseEvent {
            kind: match event.kind {
                WMEK::Move => TMEK::Move,
                WMEK::VertWheel(_) | WMEK::HorzWheel(_) | WMEK::Press(_) => TMEK::Press,
                WMEK::Release(_) => TMEK::Release,
            },
            button: match event.kind {
                WMEK::Release(ref press) | WMEK::Press(ref press) => mouse_press_to_tmb(press),
                WMEK::Move => {
                    if event.mouse_buttons == WMB::LEFT {
                        TMB::Left
                    } else if event.mouse_buttons == WMB::RIGHT {
                        TMB::Right
                    } else if event.mouse_buttons == WMB::MIDDLE {
                        TMB::Middle
                    } else {
                        TMB::None
                    }
                }
                WMEK::VertWheel(amount) => {
                    if amount > 0 {
                        TMB::WheelUp(amount as usize)
                    } else {
                        TMB::WheelDown((-amount) as usize)
                    }
                }
                WMEK::HorzWheel(amount) => {
                    if amount > 0 {
                        TMB::WheelLeft(amount as usize)
                    } else {
                        TMB::WheelRight((-amount) as usize)
                    }
                }
            },
            x: column,
            y: row,
            x_pixel_offset,
            y_pixel_offset,
            modifiers: event.modifiers,
        };

        // On macOS a matching release went to its original recipient
        // before dispatch. Never send a second one to the current pane.
        if allow_action
            && !(cfg!(target_os = "macos") && mouse_event.kind == TMEK::Release)
            && !(self.config.swallow_mouse_click_on_pane_focus && is_click_to_focus_pane)
        {
            if pane.mouse_event(mouse_event).is_ok() {
                #[cfg(target_os = "macos")]
                if matches!(event.kind, WMEK::Press(_)) {
                    self.reported_buttons
                        .retain(|(_, last)| last.button != mouse_event.button);
                    self.reported_buttons
                        .push((Arc::downgrade(&pane), mouse_event));
                } else if mouse_event.kind == TMEK::Move {
                    if let Some((_, last)) =
                        self.reported_buttons.iter_mut().find(|(owner, last)| {
                            last.button == mouse_event.button
                                && owner.ptr_eq(&Arc::downgrade(&pane))
                        })
                    {
                        *last = mouse_event;
                    }
                }
            }
        }

        match event.kind {
            WMEK::Move => {}
            _ => {
                context.invalidate();
            }
        }
    }
}

/// Whether moving the pointer between `prior` and `current` UI items requires
/// rebuilding `TabBarState`.
///
/// In the fancy tab bar, hover colors are evaluated at paint time from
/// `current_mouse_event` via `Element::hover_colors` after `context.invalidate()`,
/// so hovering across tab bar items needs no tab bar rebuild.
///
/// In the retro tab bar, hover cells are baked into `TabBarState::line`, so any
/// move that enters, leaves, or crosses within a `TabBar` item rebuilds once
/// (and non-tab-bar UI items such as splits or scrollbars never do).
fn should_rebuild_tab_bar_for_mouse_hover(
    use_fancy_tab_bar: bool,
    prior: Option<&UIItemType>,
    current: Option<&UIItemType>,
) -> bool {
    if use_fancy_tab_bar {
        return false;
    }
    matches!(prior, Some(UIItemType::TabBar(_))) || matches!(current, Some(UIItemType::TabBar(_)))
}

#[cfg(target_os = "macos")]
fn captured_release(
    last: wezterm_term::MouseEvent,
    button: &MousePress,
) -> Option<wezterm_term::MouseEvent> {
    (last.button == mouse_press_to_tmb(button)).then_some(wezterm_term::MouseEvent {
        kind: TMEK::Release,
        ..last
    })
}

#[cfg(target_os = "macos")]
#[test]
fn a_stale_release_completes_only_its_reported_button() {
    let motion = wezterm_term::MouseEvent {
        kind: TMEK::Move,
        x: 11,
        y: 6,
        x_pixel_offset: 2,
        y_pixel_offset: 3,
        button: TMB::Left,
        modifiers: window::Modifiers::NONE,
    };
    assert_eq!(captured_release(motion, &MousePress::Right), None);
    assert_eq!(
        captured_release(motion, &MousePress::Left),
        Some(wezterm_term::MouseEvent {
            kind: TMEK::Release,
            ..motion
        })
    );
}

fn mouse_column(x: f32, reporting: bool) -> usize {
    if reporting {
        x as usize
    } else {
        x.round() as usize
    }
}

#[test]
fn selection_can_round_to_the_next_column_but_mouse_reports_stay_in_the_cell() {
    assert_eq!(mouse_column(17.75, false), 18);
    assert_eq!(mouse_column(17.75, true), 17);
    assert_eq!(mouse_column(17.5, true), 17);
    assert_eq!(mouse_column(18.0, true), 18);
}

fn mouse_press_to_tmb(press: &MousePress) -> TMB {
    match press {
        MousePress::Left => TMB::Left,
        MousePress::Right => TMB::Right,
        MousePress::Middle => TMB::Middle,
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn fancy_tab_bar_never_rebuilds_on_hover_transitions() {
        let tab0 = UIItemType::TabBar(TabBarItem::Tab {
            tab_idx: 0,
            active: true,
        });
        let tab1 = UIItemType::TabBar(TabBarItem::Tab {
            tab_idx: 1,
            active: false,
        });
        assert!(!should_rebuild_tab_bar_for_mouse_hover(
            true,
            Some(&tab0),
            Some(&tab1),
        ));
        assert!(!should_rebuild_tab_bar_for_mouse_hover(
            true,
            Some(&tab0),
            None,
        ));
        assert!(!should_rebuild_tab_bar_for_mouse_hover(
            true,
            None,
            Some(&tab1),
        ));
    }

    #[test]
    fn retro_tab_bar_rebuilds_only_when_hover_touches_tab_bar() {
        let bar = UIItemType::TabBar(TabBarItem::Tab {
            tab_idx: 0,
            active: false,
        });
        let thumb = UIItemType::ScrollThumb;
        assert!(should_rebuild_tab_bar_for_mouse_hover(
            false,
            Some(&bar),
            Some(&bar),
        ));
        assert!(should_rebuild_tab_bar_for_mouse_hover(
            false,
            Some(&bar),
            None,
        ));
        assert!(should_rebuild_tab_bar_for_mouse_hover(
            false,
            None,
            Some(&bar),
        ));
        assert!(!should_rebuild_tab_bar_for_mouse_hover(
            false,
            Some(&thumb),
            None,
        ));
        assert!(!should_rebuild_tab_bar_for_mouse_hover(false, None, None));
    }
}
