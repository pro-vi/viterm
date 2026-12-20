//! The popup a folded tab group opens: the tabs the group holds, drawn as
//! the tab bar draws tabs, floating next to the group's item.
//! The fancy tab bar lays it out while it lays out the bar
//! (`build_fancy_tab_bar`), because the bar knows where the item is and how
//! the style draws a tab, and hands the layout to this modal, which only
//! draws it. The bar is painted before the modal, so a new layout is drawn in
//! the frame that made it.
use crate::tabbar::TabBarItem;
use crate::termwindow::box_model::ComputedElement;
use crate::termwindow::modal::Modal;
use crate::termwindow::UIItemType;
use crate::TermWindow;
use ::window::WindowOps;
use config::{ColorSpec, ConfigHandle};
use mux::tab::TabId;
use std::cell::{Cell, Ref, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use termwiz::color::AnsiColor;
use wezterm_term::color::{ColorAttribute, ColorPalette};
use wezterm_term::{KeyCode, KeyModifiers, MouseEvent};
use window::color::LinearRgba;

/// Which scroll position a scrollable tab group popup opens at before the user
/// scrolls it manually.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", derive(serde::Serialize, serde::Deserialize))]
pub enum PopupInitialScroll {
    Top,
    Bottom,
    Active,
}

// A tab can move or disappear after the image was made. Keep the ids and
// alphabet of the displayed choices until the next accepted layout.
#[derive(Clone, PartialEq)]
pub(crate) struct DisplayedHints {
    revision: u64,
    pub alphabet: String,
    pub groups: Vec<(usize, Vec<TabId>)>,
}

impl DisplayedHints {
    fn capture(window: &TermWindow) -> Self {
        Self {
            revision: window.modal_revision.get(),
            alphabet: window.config.quick_select_alphabet.clone(),
            groups: window
                .tab_bar
                .group_members()
                .map(|(start, ids)| (start, ids.to_vec()))
                .collect(),
        }
    }

    fn matches<'a>(&'a self, current: impl IntoIterator<Item = (usize, &'a [TabId])>) -> bool {
        current.into_iter().eq(self
            .groups
            .iter()
            .map(|(start, ids)| (*start, ids.as_slice())))
    }

    fn member(&self, owner: TabId, index: usize) -> Option<TabId> {
        self.groups
            .iter()
            .find(|(_, ids)| ids.contains(&owner))
            .and_then(|(start, ids)| ids.get(index.checked_sub(*start)?))
            .copied()
    }
}

impl TermWindow {
    pub(super) fn remember_group_hints(&mut self) {
        if self.tab_bar.folded().is_empty() {
            self.displayed_hints = None;
        } else if !self.displayed_hints.as_ref().is_some_and(|old| {
            old.revision == self.modal_revision.get()
                && old.alphabet == self.config.quick_select_alphabet
                && old.matches(self.tab_bar.group_members())
        }) {
            self.displayed_hints = Some(std::rc::Rc::new(DisplayedHints::capture(self)));
        }
    }

    // The index on a folded item can acquire different members without
    // changing the order of the tabs in the window.
    pub(super) fn displayed_groups_match(&self) -> bool {
        match &self.displayed_hints {
            Some(keys) => keys.matches(self.tab_bar.group_members()),
            None => self.tab_bar.folded().is_empty(),
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn group_hit(
        &self,
        hit: Option<&super::UIItem>,
    ) -> Option<std::rc::Rc<DisplayedHints>> {
        match &hit?.item_type {
            UIItemType::TabBar(_) => self.displayed_hints.clone(),
            _ => None,
        }
    }

    pub(super) fn group_keys(&self) -> std::borrow::Cow<'_, DisplayedHints> {
        match &self.displayed_hints {
            Some(keys) if keys.revision == self.modal_revision.get() => {
                std::borrow::Cow::Borrowed(keys.as_ref())
            }
            _ => std::borrow::Cow::Owned(DisplayedHints::capture(self)),
        }
    }

    fn popup_member(&self, index: usize) -> Option<TabId> {
        self.open_popup_tab()
            .and_then(|open| self.group_keys().member(open, index))
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn popup_hit(&self, hit: Option<&super::UIItem>) -> Option<TabId> {
        match &hit?.item_type {
            UIItemType::TabGroupPopup(Some(index)) => self.popup_member(*index),
            _ => None,
        }
    }

    pub(super) fn pick_group_member(&mut self, index: usize) {
        let current = self.popup_member(index).and_then(|tab| {
            mux::Mux::get()
                .get_window(self.mux_window_id)
                .and_then(|w| w.get_tab_idx_for_id(tab))
        });
        if let Some(idx) = current {
            self.activate_tab(idx as isize).ok();
        } else {
            log::warn!("The displayed tab is no longer in this window");
        }
        self.close_tab_group_popup();
    }
}

#[test]
fn group_keys_refer_to_the_displayed_member() {
    let keys = DisplayedHints {
        revision: 1,
        alphabet: "qa".into(),
        groups: vec![(2, vec![7, 4]), (4, vec![6, 9])],
    };
    assert_eq!(keys.member(7, 3), Some(4));
    assert_eq!(keys.member(7, 4), None);
    assert_eq!(keys.member(6, 3), None);
    assert_eq!(keys.member(10, 3), None);
    let mut reordered = keys.clone();
    reordered.groups[0].1.reverse();
    assert_ne!(keys.member(7, 3), reordered.member(7, 3));
    let tabs = [7, 4, 6, 9];
    assert!(keys.matches([(2, &tabs[..2]), (4, &tabs[2..])]));
    assert!(!keys.matches([(2, &tabs[..3]), (5, &tabs[3..])]));
    assert!(!keys.matches([(2, &tabs[..2])]));
    assert!(!keys.matches([(2, &tabs[..2]), (5, &tabs[2..])]));
}

pub struct TabGroupPopup {
    /// A tab of the group the popup lists. Tab indices change when tabs
    /// move; the id names the group for as long as the tab is in it.
    pub tab_id: TabId,
    /// The tab it was opened for, drawn marked: `window:open_tab_group_popup`
    /// opens a group for one of its tabs without activating it.
    pub marked: Option<TabId>,
    /// The tab that was active when it opened. Activating another tab, by
    /// any path, closes it.
    pub opened_on: Option<TabId>,
    /// When true (opened by clicking a folded group in the tab bar after
    /// activating its last-active tab), the active pane renders unfocused and
    /// plain typing keys are swallowed until the user picks a sibling, presses
    /// Escape, or clicks the pane.
    pub unfocus_pane: bool,
    /// Initial vertical scroll target when opening an overflowing grid popup
    /// (for example from a left or right inline-expand stub).
    pub initial_scroll: PopupInitialScroll,
    /// Whether `initial_scroll` has been applied (or overridden by user scroll).
    scroll_initialized: Cell<bool>,
    /// First visible row when the popup lays out into a scrollable grid.
    scroll_row: Cell<usize>,
    /// Largest valid `scroll_row` from the latest layout pass.
    max_scroll_row: Cell<usize>,
    elements: RefCell<Vec<ComputedElement>>,
}

#[cfg(target_os = "macos")]
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) struct PopupView {
    tab_id: TabId,
    marked: Option<TabId>,
    opened_on: Option<TabId>,
    unfocus_pane: bool,
    initial_scroll: PopupInitialScroll,
    scroll: Option<usize>,
}

/// Scroll bounds change when the new layout wraps at a different width.
/// They become input state only when that layout is accepted.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(super) struct PopupLayout {
    tab_id: TabId,
    top: usize,
    max: usize,
}

#[cfg(target_os = "macos")]
impl PopupLayout {
    pub(super) fn measured(view: &TermWindow) -> Option<Self> {
        let modal = view.get_modal()?;
        let popup = modal.downcast_ref::<TabGroupPopup>()?;
        Some(Self {
            tab_id: popup.tab_id,
            top: popup.scroll_row(),
            max: popup.max_scroll_row.get(),
        })
    }

    pub(super) fn matches(&self, model: &PopupView, tabs: &crate::tabbar::TabBarState) -> bool {
        self.tab_id == model.tab_id
            && self.top <= self.max
            && tabs
                .folded_group_of(self.tab_id)
                .is_some_and(|index| self.max < tabs.folded()[index].ids.len())
            && model.scroll.is_none_or(|top| self.top == top.min(self.max))
    }

    pub(super) fn apply(self, term: &TermWindow) {
        if let Some(modal) = term.get_modal() {
            if let Some(p) = modal
                .downcast_ref::<TabGroupPopup>()
                .filter(|p| p.tab_id == self.tab_id)
            {
                p.scroll_row.set(self.top);
                p.max_scroll_row.set(self.max);
                p.scroll_initialized.set(true);
            }
        }
    }
}

#[cfg(target_os = "macos")]
impl PopupView {
    pub(super) fn install(&self, view: &mut TermWindow) {
        if view.get_modal().is_some_and(|m| {
            m.downcast_ref::<TabGroupPopup>()
                .is_some_and(|p| p.presentation() == *self)
        }) {
            return;
        }
        let popup = TabGroupPopup::new(self.tab_id, self.marked, self.opened_on)
            .with_unfocused_pane(self.unfocus_pane)
            .with_initial_scroll(self.initial_scroll);
        if let Some(row) = self.scroll {
            popup.scroll_row.set(row);
            popup.scroll_initialized.set(true);
        }
        view.set_modal(std::rc::Rc::new(popup));
        view.invalidate_fancy_tab_bar();
    }

    pub(super) fn is_drawn(&self, view: &TermWindow) -> bool {
        view.get_modal().is_some_and(|m| {
            m.downcast_ref::<TabGroupPopup>()
                .is_some_and(|p| p.tab_id == self.tab_id && !p.elements.borrow().is_empty())
        })
    }
}

impl TabGroupPopup {
    #[cfg(target_os = "macos")]
    pub(super) fn presentation(&self) -> PopupView {
        PopupView {
            tab_id: self.tab_id,
            marked: self.marked,
            opened_on: self.opened_on,
            unfocus_pane: self.unfocus_pane,
            initial_scroll: self.initial_scroll,
            scroll: self.scroll_initialized.get().then(|| self.scroll_row()),
        }
    }

    pub fn new(tab_id: TabId, marked: Option<TabId>, opened_on: Option<TabId>) -> Self {
        Self {
            tab_id,
            marked,
            opened_on,
            unfocus_pane: false,
            initial_scroll: PopupInitialScroll::Top,
            scroll_initialized: Cell::new(false),
            scroll_row: Cell::new(0),
            max_scroll_row: Cell::new(0),
            elements: RefCell::new(vec![]),
        }
    }

    pub fn with_unfocused_pane(mut self, unfocus_pane: bool) -> Self {
        self.unfocus_pane = unfocus_pane;
        self
    }

    pub fn with_initial_scroll(mut self, initial_scroll: PopupInitialScroll) -> Self {
        self.initial_scroll = initial_scroll;
        self
    }

    pub fn set_elements(&self, elements: Vec<ComputedElement>) {
        *self.elements.borrow_mut() = elements;
    }

    pub fn scroll_row(&self) -> usize {
        self.scroll_row.get()
    }

    pub fn set_scroll_bounds(&self, max_scroll_row: usize) {
        self.max_scroll_row.set(max_scroll_row);
        let clamped = self.scroll_row.get().min(max_scroll_row);
        self.scroll_row.set(clamped);
    }

    /// Updates scroll bounds for the current grid layout, applying
    /// `initial_scroll` once on first layout, and returns the first visible row.
    pub fn resolve_scroll_row(
        &self,
        max_scroll_row: usize,
        active_row: Option<usize>,
        visible_rows: usize,
    ) -> usize {
        self.max_scroll_row.set(max_scroll_row);
        if !self.scroll_initialized.get() {
            let start = initial_scroll_row(
                self.initial_scroll,
                max_scroll_row,
                active_row,
                visible_rows,
            );
            self.scroll_row.set(start);
            self.scroll_initialized.set(true);
            start
        } else {
            let clamped = self.scroll_row.get().min(max_scroll_row);
            self.scroll_row.set(clamped);
            clamped
        }
    }

    pub fn scroll_by(&self, delta: isize, term_window: &mut TermWindow) -> bool {
        self.scroll_initialized.set(true);
        let current = self.scroll_row.get();
        let next = clamp_scroll_row(current, delta, self.max_scroll_row.get());
        if next != current {
            self.scroll_row.set(next);
            term_window.invalidate_fancy_tab_bar();
            if let Some(window) = term_window.window.as_ref() {
                window.invalidate();
            }
            true
        } else {
            false
        }
    }
}

/// Computes the starting scroll row for a newly opened grid popup.
pub fn initial_scroll_row(
    target: PopupInitialScroll,
    max_scroll_row: usize,
    active_row: Option<usize>,
    visible_rows: usize,
) -> usize {
    if max_scroll_row == 0 {
        return 0;
    }
    match target {
        PopupInitialScroll::Top => 0,
        PopupInitialScroll::Bottom => max_scroll_row,
        PopupInitialScroll::Active => active_row
            .map(|row| {
                row.saturating_sub(visible_rows.saturating_sub(1))
                    .min(max_scroll_row)
            })
            .unwrap_or(0),
    }
}

/// Maximum number of grid rows shown at once before vertical scrolling kicks in.
pub const MAX_GRID_VISIBLE_ROWS: usize = 8;

/// Minimum tab count at which a wide popup switches from 2 columns to 3.
pub const THREE_COL_MIN_ITEMS: usize = 10;

/// Grid dimensions for a tab group popup that exceeds one horizontal row.
#[derive(Debug, Clone, PartialEq)]
pub struct PopupGridPlan {
    pub cols: usize,
    pub total_rows: usize,
    pub visible_rows: usize,
    pub cell_width: f32,
    pub max_scroll_row: usize,
}

/// Plans an aligned multi-column grid (1 to 3 columns, row-major) that stays
/// within `max_content_width` and `max_content_height`. When all rows fit,
/// `max_scroll_row` is 0 and no scroll footer is needed; otherwise
/// `footer_height + row_gap` is reserved so the scrollable popup stays inside
/// its vertical budget.
#[allow(clippy::too_many_arguments)]
pub fn plan_popup_grid(
    count: usize,
    max_content_width: f32,
    max_content_height: f32,
    row_height: f32,
    col_gap: f32,
    row_gap: f32,
    footer_height: f32,
    min_col_width: f32,
    preferred_col_width: f32,
) -> PopupGridPlan {
    if count == 0 {
        return PopupGridPlan {
            cols: 1,
            total_rows: 0,
            visible_rows: 0,
            cell_width: min_col_width.min(max_content_width).max(1.).floor(),
            max_scroll_row: 0,
        };
    }

    let cols =
        if count >= THREE_COL_MIN_ITEMS && 3. * min_col_width + 2. * col_gap <= max_content_width {
            3
        } else if count >= 2 && 2. * min_col_width + col_gap <= max_content_width {
            2
        } else {
            1
        };

    let slot_width = ((max_content_width - (cols - 1) as f32 * col_gap) / cols as f32)
        .floor()
        .max(1.);
    let target_width = preferred_col_width.ceil().max(min_col_width.ceil());
    let cell_width = slot_width.min(target_width).max(1.);

    let total_rows = (count + cols - 1) / cols;
    let rows_for_height = |avail: f32| -> usize {
        if row_height <= 0. {
            return total_rows.min(MAX_GRID_VISIBLE_ROWS).max(1);
        }
        (((avail + row_gap) / (row_height + row_gap)).floor() as isize).max(1) as usize
    };

    let cap_without_footer = rows_for_height(max_content_height).min(MAX_GRID_VISIBLE_ROWS);
    let (visible_rows, max_scroll_row) = if total_rows <= cap_without_footer {
        (total_rows, 0)
    } else {
        let avail_with_footer = (max_content_height - footer_height - row_gap).max(row_height);
        let visible = rows_for_height(avail_with_footer)
            .min(MAX_GRID_VISIBLE_ROWS)
            .min(total_rows)
            .max(1);
        (visible, total_rows.saturating_sub(visible))
    };

    PopupGridPlan {
        cols,
        total_rows,
        visible_rows,
        cell_width,
        max_scroll_row,
    }
}

/// Clamps a vertical scroll step into `0..=max_scroll_row`.
pub fn clamp_scroll_row(current: usize, delta: isize, max_scroll_row: usize) -> usize {
    if delta < 0 {
        current.saturating_sub(delta.unsigned_abs())
    } else {
        current.saturating_add(delta as usize).min(max_scroll_row)
    }
}

/// Row scroll delta for arrow/page keys when the popup has more rows than fit
/// vertically, or `None` when the key is not a scroll navigation key.
pub fn scroll_key_delta(key: &KeyCode, mods: KeyModifiers, max_scroll_row: usize) -> Option<isize> {
    if max_scroll_row == 0 || mods != KeyModifiers::NONE {
        return None;
    }
    match key {
        KeyCode::UpArrow => Some(-1),
        KeyCode::DownArrow => Some(1),
        KeyCode::PageUp => Some(-4),
        KeyCode::PageDown => Some(4),
        _ => None,
    }
}

/// Whether a key press should be swallowed while the popup holds focus away
/// from the active pane. Escape closes the popup, and Cmd/Ctrl/Alt keys pass
/// on to key bindings; plain typing keys stay out of the unfocused pane.
pub fn should_swallow_key(unfocus_pane: bool, key: &KeyCode, mods: KeyModifiers) -> bool {
    if !unfocus_pane {
        return false;
    }
    if matches!((key, mods), (KeyCode::Escape, KeyModifiers::NONE)) {
        return false;
    }
    !mods.intersects(KeyModifiers::SUPER | KeyModifiers::CTRL | KeyModifiers::ALT)
}

/// The 0-based tab index to land on in a folded group: whichever member tab
/// was activated most recently according to `recency`, or the group's first
/// tab when none of its members have been visited yet in this window.
pub fn last_active_in_group(
    tabs: &Range<usize>,
    ids: &[TabId],
    recency: &HashMap<TabId, u64>,
) -> usize {
    ids.iter()
        .enumerate()
        .filter_map(|(offset, id)| recency.get(id).map(|&seq| (seq, offset)))
        .max_by_key(|&(seq, _)| seq)
        .map(|(_, offset)| tabs.start + offset)
        .unwrap_or(tabs.start)
}

impl Modal for TabGroupPopup {
    /// Clicks reach the popup as UI items (`UIItemType::TabGroupPopup`).
    fn mouse_event(&self, _event: MouseEvent, _term_window: &mut TermWindow) -> anyhow::Result<()> {
        Ok(())
    }

    /// A tab's hint activates that tab and Escape closes the popup. A key
    /// with Cmd, Ctrl or Alt goes on to the key bindings with the popup
    /// open, so a binding such as ActivateTab still works. Any other key
    /// closes the popup and goes on as it would with no popup — unless
    /// `unfocus_pane` is set (clicked folder preview), in which case stray
    /// typing keys are swallowed until the user picks a sibling, presses
    /// Escape, or clicks the pane. With an overlay over the active tab, such
    /// as quick select, the popup closes and the overlay gets the key.
    fn key_down(
        &self,
        key: KeyCode,
        mods: KeyModifiers,
        term_window: &mut TermWindow,
    ) -> anyhow::Result<bool> {
        if term_window.active_tab_has_overlay() {
            term_window.close_tab_group_popup();
            return Ok(false);
        }
        if let Some(delta) = scroll_key_delta(&key, mods, self.max_scroll_row.get()) {
            self.scroll_by(delta, term_window);
            return Ok(true);
        }
        let keys = term_window.group_keys();
        let tabs = keys
            .groups
            .iter()
            .find(|(_, ids)| ids.contains(&self.tab_id));
        let count = tabs.map_or(0, |(_, ids)| ids.len());
        let first = tabs.map_or(0, |(first, _)| *first);
        let hints = hints(&keys.alphabet, count);
        drop(keys);
        match key_on_hints(&key, mods, &hints) {
            HintKey::Pick(k) => {
                term_window.pick_group_member(first + k);
                Ok(true)
            }
            HintKey::Close => {
                term_window.close_tab_group_popup();
                Ok(true)
            }
            HintKey::Leave if self.unfocus_pane => Ok(true),
            HintKey::Leave => {
                if self.unfocus_pane {
                    Ok(true)
                } else {
                    term_window.close_tab_group_popup();
                    Ok(false)
                }
            }
            HintKey::Pass => Ok(false),
        }
    }

    /// A key with Cmd, Ctrl or Alt that no key assignment took closes the
    /// popup and goes on to the pane, unless `unfocus_pane` holds focus away
    /// from the preview pane.
    fn key_down_unbound(
        &self,
        _key: KeyCode,
        _mods: KeyModifiers,
        term_window: &mut TermWindow,
    ) -> bool {
        if self.unfocus_pane {
            return false;
        }
        term_window.close_tab_group_popup();
        true
    }

    fn computed_element(
        &self,
        _term_window: &mut TermWindow,
    ) -> anyhow::Result<Ref<'_, [ComputedElement]>> {
        Ok(Ref::map(self.elements.borrow(), |elements| {
            elements.as_slice()
        }))
    }

    /// The layout comes from the tab bar build, so this asks for the next one.
    fn reconfigure(&self, term_window: &mut TermWindow) {
        term_window.invalidate_fancy_tab_bar();
    }
}

/// The hints for `count` items: the first `count` distinct characters of
/// `alphabet` (the `quick_select_alphabet` option), lowercased. Fewer when
/// the alphabet is shorter, so the items past its end get none.
pub fn hints(alphabet: &str, count: usize) -> Vec<char> {
    let mut out: Vec<char> = vec![];
    for c in alphabet.chars().flat_map(char::to_lowercase) {
        if out.len() == count {
            break;
        }
        if !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

/// What a key press does while hints are drawn.
#[derive(Debug, PartialEq, Eq)]
pub enum HintKey {
    /// The key is item `k`'s hint.
    Pick(usize),
    /// Escape: close, and the key goes no further.
    Close,
    /// Any other key without Cmd, Ctrl or Alt: close, and the key goes on as
    /// it would with nothing open.
    Leave,
    /// A key with Cmd, Ctrl or Alt, or a modifier key on its own: stay open,
    /// and the key goes on to the key bindings.
    Pass,
}

/// How `key` with `mods` is read while hints are drawn, `hints` being the
/// character of each item, in order.
pub fn key_on_hints(key: &KeyCode, mods: KeyModifiers, hints: &[char]) -> HintKey {
    if key.is_modifier() {
        return HintKey::Pass;
    }
    if mods.intersects(KeyModifiers::SUPER | KeyModifiers::CTRL | KeyModifiers::ALT) {
        return HintKey::Pass;
    }
    match key {
        KeyCode::Escape if mods == KeyModifiers::NONE => HintKey::Close,
        KeyCode::Char(c) => match hints.iter().position(|h| h == c) {
            Some(k) => HintKey::Pick(k),
            None => HintKey::Leave,
        },
        _ => HintKey::Leave,
    }
}

/// The foreground and background a hint is drawn in: quick select's label
/// colors, with the fallback quick select uses when they are not set.
pub fn hint_attributes(config: &ConfigHandle) -> (ColorAttribute, ColorAttribute) {
    let colors = &config.resolved_palette;
    (
        colors
            .quick_select_label_fg
            .unwrap_or(ColorSpec::from(AnsiColor::Olive))
            .into(),
        colors
            .quick_select_label_bg
            .unwrap_or(ColorSpec::from(AnsiColor::Black))
            .into(),
    )
}

/// `hint_attributes`, resolved for drawing an element.
pub fn hint_colors(config: &ConfigHandle, palette: &ColorPalette) -> (LinearRgba, LinearRgba) {
    let (fg, bg) = hint_attributes(config);
    (
        palette.resolve_fg(fg).to_linear(),
        palette.resolve_bg(bg).to_linear(),
    )
}

/// What a mouse press does while a popup is open, by what it lands on.
#[derive(Debug, PartialEq, Eq)]
pub enum PressOnPopup {
    /// On the popup, or on a group's item, which toggles its popup: the
    /// press is handled as it is.
    Keep,
    /// Elsewhere in the tab bar: the popup closes, then the press does what
    /// it does with no popup.
    CloseAndAct,
    /// Anywhere else, such as a pane: the popup closes, and the press and its
    /// release go no further.
    CloseOnly,
}

pub fn press_on_popup(item: Option<&UIItemType>) -> PressOnPopup {
    match item {
        Some(UIItemType::TabGroupPopup(_))
        | Some(UIItemType::TabBar(TabBarItem::TabGroup { .. }))
        | Some(UIItemType::TabBar(TabBarItem::TabGroupStub { .. })) => PressOnPopup::Keep,
        Some(UIItemType::TabBar(_)) | Some(UIItemType::CloseTab(_)) => PressOnPopup::CloseAndAct,
        _ => PressOnPopup::CloseOnly,
    }
}

/// Where the popup goes, in window pixels: its top left corner (snapped to
/// whole pixels), and whether it sits above its item. It is centred on the
/// item it opened from and kept `margin` pixels inside the window, `gap`
/// pixels past the item. It goes toward the window edge the tab bar sits on
/// when the bar's rows there hold it, so it covers tab bar rows rather than
/// the panes' last lines; otherwise it goes the other way, as with a one-row
/// tab bar.
pub fn popup_origin(
    item: euclid::default::Rect<f32>,
    popup: euclid::default::Size2D<f32>,
    window_width: f32,
    bar: euclid::default::Rect<f32>,
    bar_at_bottom: bool,
    gap: f32,
    margin: f32,
) -> (euclid::default::Point2D<f32>, bool) {
    let centre = item.origin.x + item.size.width / 2.;
    let min_x = margin.ceil();
    let max_x = (window_width - popup.width - margin).floor().max(min_x);
    let x = (centre - popup.width / 2.).floor().clamp(min_x, max_x);
    let below = item.max_y() + gap;
    let above = item.origin.y - gap - popup.height;
    let fits_below = below + popup.height <= bar.max_y();
    let fits_above = above >= bar.origin.y;
    let is_above = if bar_at_bottom {
        !fits_below
    } else {
        fits_above
    };
    let y = if is_above { above } else { below };
    (euclid::point2(x, y.max(0.).floor()), is_above)
}

/// Where the point under (or over) the popup goes: at the item's centre,
/// snapped to whole pixels, and never past the popup's own corners.
pub fn point_x(
    item: euclid::default::Rect<f32>,
    popup_x: f32,
    popup_width: f32,
    point_width: f32,
    inset: f32,
) -> f32 {
    let centre = item.origin.x + item.size.width / 2.;
    let min = (popup_x + inset).ceil();
    let max = (popup_x + popup_width - inset - point_width)
        .floor()
        .max(min);
    (centre - point_width / 2.).floor().clamp(min, max)
}

#[cfg(test)]
mod test {
    use super::*;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> euclid::default::Rect<f32> {
        euclid::rect(x, y, w, h)
    }

    #[test]
    fn a_popup_over_a_bottom_bar_sits_above_its_item_centred_on_it() {
        let o = popup_origin(
            rect(600., 900., 100., 30.),
            euclid::size2(300., 40.),
            1440.,
            rect(0., 900., 1440., 30.),
            true,
            8.,
            4.,
        );
        assert_eq!(o, (euclid::point2(500., 852.), true));
    }

    #[test]
    fn a_popup_under_a_top_bar_sits_below_its_item() {
        let o = popup_origin(
            rect(600., 0., 100., 30.),
            euclid::size2(300., 40.),
            1440.,
            rect(0., 0., 1440., 30.),
            false,
            8.,
            4.,
        );
        assert_eq!(o, (euclid::point2(500., 38.), false));
    }

    #[test]
    fn a_popup_near_an_edge_stays_inside_the_window() {
        let bar = rect(0., 900., 1440., 30.);
        let right = popup_origin(
            rect(1400., 900., 40., 30.),
            euclid::size2(300., 40.),
            1440.,
            bar,
            true,
            8.,
            4.,
        );
        assert_eq!(right.0.x, 1136.);
        let left = popup_origin(
            rect(0., 900., 40., 30.),
            euclid::size2(300., 40.),
            1440.,
            bar,
            true,
            8.,
            4.,
        );
        assert_eq!(left.0.x, 4.);
    }

    #[test]
    fn a_popup_wider_than_the_window_starts_at_its_margin() {
        let o = popup_origin(
            rect(100., 900., 40., 30.),
            euclid::size2(2000., 40.),
            1440.,
            rect(0., 900., 1440., 30.),
            true,
            8.,
            4.,
        );
        assert_eq!(o.0.x, 4.);
    }

    #[test]
    fn a_popup_over_a_bottom_bar_covers_the_rows_below_its_item_when_they_hold_it() {
        let bar = rect(0., 840., 1440., 90.);
        let first_row = popup_origin(
            rect(600., 840., 100., 30.),
            euclid::size2(300., 40.),
            1440.,
            bar,
            true,
            8.,
            4.,
        );
        assert_eq!(first_row, (euclid::point2(500., 878.), false));
        let last_row = popup_origin(
            rect(600., 900., 100., 30.),
            euclid::size2(300., 40.),
            1440.,
            bar,
            true,
            8.,
            4.,
        );
        assert_eq!(last_row, (euclid::point2(500., 852.), true));
    }

    #[test]
    fn a_popup_under_a_top_bar_covers_the_rows_above_its_item_when_they_hold_it() {
        let bar = rect(0., 0., 1440., 90.);
        let last_row = popup_origin(
            rect(600., 60., 100., 30.),
            euclid::size2(300., 40.),
            1440.,
            bar,
            false,
            8.,
            4.,
        );
        assert_eq!(last_row, (euclid::point2(500., 12.), true));
        let first_row = popup_origin(
            rect(600., 0., 100., 30.),
            euclid::size2(300., 40.),
            1440.,
            bar,
            false,
            8.,
            4.,
        );
        assert_eq!(first_row, (euclid::point2(500., 38.), false));
    }

    #[test]
    fn a_press_on_the_popup_or_a_group_keeps_it() {
        assert_eq!(
            press_on_popup(Some(&UIItemType::TabGroupPopup(Some(3)))),
            PressOnPopup::Keep
        );
        let group = UIItemType::TabBar(TabBarItem::TabGroup {
            group_idx: 0,
            active: false,
        });
        assert_eq!(press_on_popup(Some(&group)), PressOnPopup::Keep);
    }

    #[test]
    fn a_press_elsewhere_in_the_tab_bar_closes_it_and_still_acts() {
        let tab = UIItemType::TabBar(TabBarItem::Tab {
            tab_idx: 1,
            active: false,
        });
        assert_eq!(press_on_popup(Some(&tab)), PressOnPopup::CloseAndAct);
        assert_eq!(
            press_on_popup(Some(&UIItemType::TabBar(TabBarItem::NewTabButton))),
            PressOnPopup::CloseAndAct
        );
        assert_eq!(
            press_on_popup(Some(&UIItemType::TabBar(TabBarItem::None))),
            PressOnPopup::CloseAndAct
        );
        assert_eq!(
            press_on_popup(Some(&UIItemType::CloseTab(2))),
            PressOnPopup::CloseAndAct
        );
    }

    #[test]
    fn a_press_anywhere_else_only_closes_it() {
        assert_eq!(press_on_popup(None), PressOnPopup::CloseOnly);
        assert_eq!(
            press_on_popup(Some(&UIItemType::ScrollThumb)),
            PressOnPopup::CloseOnly
        );
    }

    #[test]
    fn hints_are_the_alphabet_lowercased_one_per_item() {
        assert_eq!(hints("asdfqwer", 3), vec!['a', 's', 'd']);
        assert_eq!(hints("ASDF", 2), vec!['a', 's']);
        assert_eq!(hints("as", 5), vec!['a', 's']);
        assert_eq!(hints("aAsd", 3), vec!['a', 's', 'd']);
    }

    #[test]
    fn an_empty_alphabet_gives_no_hints() {
        assert!(hints("", 4).is_empty());
        assert_eq!(
            key_on_hints(&KeyCode::Char('a'), KeyModifiers::NONE, &hints("", 4)),
            HintKey::Leave
        );
    }

    #[test]
    fn a_hint_picks_its_item() {
        let h = hints("asd", 3);
        assert_eq!(
            key_on_hints(&KeyCode::Char('s'), KeyModifiers::NONE, &h),
            HintKey::Pick(1)
        );
        assert_eq!(
            key_on_hints(&KeyCode::Char('a'), KeyModifiers::NONE, &h),
            HintKey::Pick(0)
        );
    }

    #[test]
    fn a_letter_past_the_hints_in_force_leaves() {
        let h = hints("asdf", 3);
        assert_eq!(
            key_on_hints(&KeyCode::Char('f'), KeyModifiers::NONE, &h),
            HintKey::Leave
        );
        assert_eq!(
            key_on_hints(&KeyCode::Char('y'), KeyModifiers::NONE, &h),
            HintKey::Leave
        );
        assert_eq!(
            key_on_hints(&KeyCode::Enter, KeyModifiers::NONE, &h),
            HintKey::Leave
        );
    }

    #[test]
    fn a_capital_letter_is_not_a_hint() {
        assert_eq!(
            key_on_hints(&KeyCode::Char('S'), KeyModifiers::SHIFT, &hints("asd", 3)),
            HintKey::Leave
        );
    }

    #[test]
    fn escape_closes_and_shift_escape_leaves() {
        let h = hints("asd", 3);
        assert_eq!(
            key_on_hints(&KeyCode::Escape, KeyModifiers::NONE, &h),
            HintKey::Close
        );
        assert_eq!(
            key_on_hints(&KeyCode::Escape, KeyModifiers::SHIFT, &h),
            HintKey::Leave
        );
    }

    #[test]
    fn a_key_with_cmd_ctrl_or_alt_passes_to_the_bindings() {
        let h = hints("asd", 3);
        for mods in [KeyModifiers::SUPER, KeyModifiers::CTRL, KeyModifiers::ALT] {
            assert_eq!(key_on_hints(&KeyCode::Char('5'), mods, &h), HintKey::Pass);
            assert_eq!(key_on_hints(&KeyCode::Char('s'), mods, &h), HintKey::Pass);
        }
        assert_eq!(
            key_on_hints(
                &KeyCode::Char('F'),
                KeyModifiers::ALT | KeyModifiers::SHIFT,
                &h
            ),
            HintKey::Pass
        );
    }

    #[test]
    fn a_modifier_key_on_its_own_passes() {
        let h = hints("asd", 3);
        assert_eq!(
            key_on_hints(&KeyCode::Super, KeyModifiers::NONE, &h),
            HintKey::Pass
        );
        assert_eq!(
            key_on_hints(&KeyCode::Shift, KeyModifiers::NONE, &h),
            HintKey::Pass
        );
    }

    #[test]
    fn the_point_aims_at_the_item_but_stays_inside_the_popup() {
        assert_eq!(
            point_x(rect(600., 900., 100., 30.), 500., 300., 12., 10.),
            644.
        );
        assert_eq!(
            point_x(rect(1400., 900., 40., 30.), 1136., 300., 12., 10.),
            1414.
        );
        assert_eq!(point_x(rect(0., 900., 40., 30.), 4., 300., 12., 10.), 14.);
    }

    #[test]
    fn popup_origin_and_point_x_snap_to_whole_pixels() {
        // Odd item width against even popup width produces a .5 centre before snapping.
        let odd_item = popup_origin(
            rect(600., 900., 101., 30.),
            euclid::size2(300., 40.),
            1440.,
            rect(0., 900., 1440., 30.),
            true,
            8.,
            4.,
        );
        assert_eq!(odd_item, (euclid::point2(500., 852.), true));

        // Even item width against odd popup width also produces a .5 centre before snapping.
        let odd_popup = popup_origin(
            rect(600., 900., 100., 30.),
            euclid::size2(301., 40.),
            1440.,
            rect(0., 900., 1440., 30.),
            true,
            8.,
            4.,
        );
        assert_eq!(odd_popup, (euclid::point2(499., 852.), true));

        // Unclamped odd item width for point_x floors instead of leaving .5.
        assert_eq!(
            point_x(rect(600., 900., 101., 30.), 500., 300., 12., 10.),
            644.
        );

        // Fractional inset (such as cell_height / 2. on an odd cell height) clamps
        // inward to whole pixels on both edges.
        assert_eq!(point_x(rect(0., 900., 20., 30.), 4., 300., 12., 13.5), 18.);
        assert_eq!(
            point_x(rect(1400., 900., 40., 30.), 1136., 300., 12., 13.5),
            1410.
        );
    }

    #[test]
    fn last_active_in_group_picks_most_recently_visited_or_first_tab() {
        let mut recency = HashMap::new();
        assert_eq!(last_active_in_group(&(5..8), &[50, 51, 52], &recency), 5);

        recency.insert(52, 10);
        recency.insert(51, 25);
        recency.insert(50, 12);
        assert_eq!(last_active_in_group(&(5..8), &[50, 51, 52], &recency), 6);

        // If the most recent tab closed and left the group, falls back to the next most recent.
        assert_eq!(last_active_in_group(&(5..7), &[50, 52], &recency), 5);
    }

    #[test]
    fn unfocused_popup_swallows_plain_keys_but_passes_escape_and_shortcuts() {
        assert!(!should_swallow_key(
            false,
            &KeyCode::Char('x'),
            KeyModifiers::NONE
        ));
        assert!(should_swallow_key(
            true,
            &KeyCode::Char('x'),
            KeyModifiers::NONE
        ));
        assert!(should_swallow_key(
            true,
            &KeyCode::Enter,
            KeyModifiers::NONE
        ));
        assert!(!should_swallow_key(
            true,
            &KeyCode::Escape,
            KeyModifiers::NONE
        ));
        assert!(!should_swallow_key(
            true,
            &KeyCode::Char('f'),
            KeyModifiers::ALT | KeyModifiers::SHIFT
        ));
        assert!(!should_swallow_key(
            true,
            &KeyCode::Char('1'),
            KeyModifiers::SUPER
        ));
    }

    #[test]
    fn plan_popup_grid_picks_columns_and_caps_width_within_window() {
        // 14 items on a wide window use 3 columns, hugging preferred_col_width.
        let wide = plan_popup_grid(14, 1800., 600., 36., 12., 6., 28., 280., 420.);
        assert_eq!(wide.cols, 3);
        assert_eq!(wide.total_rows, 5);
        assert_eq!(wide.visible_rows, 5);
        assert_eq!(wide.cell_width, 420.);
        assert_eq!(wide.max_scroll_row, 0);

        // 7 items stay 2 columns even on a wide window.
        let med = plan_popup_grid(7, 1800., 600., 36., 12., 6., 28., 280., 420.);
        assert_eq!(med.cols, 2);
        assert_eq!(med.total_rows, 4);
        assert_eq!(med.visible_rows, 4);

        // Narrow window where 3 columns won't fit falls back to 2 columns capped to slot width.
        let narrow = plan_popup_grid(14, 700., 600., 36., 12., 6., 28., 280., 500.);
        assert_eq!(narrow.cols, 2);
        assert_eq!(narrow.cell_width, 344.);
        assert_eq!(narrow.total_rows, 7);
        assert_eq!(narrow.visible_rows, 7);

        // Ultra-narrow window where 2 columns won't fit falls back to 1 column.
        let tiny = plan_popup_grid(6, 400., 600., 36., 12., 6., 28., 280., 500.);
        assert_eq!(tiny.cols, 1);
        assert_eq!(tiny.cell_width, 400.);
    }

    #[test]
    fn plan_popup_grid_reserves_footer_and_scrolls_when_rows_exceed_budget() {
        // 22 items in 2 columns = 11 rows, exceeding MAX_GRID_VISIBLE_ROWS (8).
        let tall = plan_popup_grid(22, 700., 800., 36., 12., 6., 28., 280., 400.);
        assert_eq!(tall.cols, 2);
        assert_eq!(tall.total_rows, 11);
        assert_eq!(tall.visible_rows, 8);
        assert_eq!(tall.max_scroll_row, 3);

        // Short vertical window reserves footer height so total popup fits inside budget.
        // Without footer: floor((170 + 6) / 42) = 4 rows (total 7 > 4 -> needs footer).
        // With footer (28 + 6 = 34): floor((136 + 6) / 42) = 3 rows.
        let short = plan_popup_grid(14, 700., 170., 36., 12., 6., 28., 280., 400.);
        assert_eq!(short.visible_rows, 3);
        assert_eq!(short.max_scroll_row, 4);
        let used_h = short.visible_rows as f32 * 36.
            + short.visible_rows.saturating_sub(1) as f32 * 6.
            + 6.
            + 28.;
        assert!(used_h <= 170., "used_h={} exceeded budget 170", used_h);
    }

    #[test]
    fn scroll_row_clamps_and_arrow_keys_only_activate_when_scrollable() {
        assert_eq!(clamp_scroll_row(0, -1, 3), 0);
        assert_eq!(clamp_scroll_row(0, 1, 3), 1);
        assert_eq!(clamp_scroll_row(2, 4, 3), 3);
        assert_eq!(clamp_scroll_row(3, -4, 3), 0);

        assert_eq!(
            scroll_key_delta(&KeyCode::DownArrow, KeyModifiers::NONE, 0),
            None
        );
        assert_eq!(
            scroll_key_delta(&KeyCode::DownArrow, KeyModifiers::NONE, 2),
            Some(1)
        );
        assert_eq!(
            scroll_key_delta(&KeyCode::UpArrow, KeyModifiers::NONE, 2),
            Some(-1)
        );
        assert_eq!(
            scroll_key_delta(&KeyCode::PageDown, KeyModifiers::NONE, 2),
            Some(4)
        );
        assert_eq!(
            scroll_key_delta(&KeyCode::DownArrow, KeyModifiers::SUPER, 2),
            None
        );
    }

    #[test]
    fn initial_scroll_row_targets_top_bottom_and_active_row() {
        assert_eq!(
            initial_scroll_row(PopupInitialScroll::Top, 4, Some(9), 6),
            0
        );
        assert_eq!(
            initial_scroll_row(PopupInitialScroll::Bottom, 4, Some(0), 6),
            4
        );
        assert_eq!(
            initial_scroll_row(PopupInitialScroll::Active, 4, Some(2), 6),
            0
        );
        assert_eq!(
            initial_scroll_row(PopupInitialScroll::Active, 4, Some(8), 6),
            3
        );
        assert_eq!(
            initial_scroll_row(PopupInitialScroll::Bottom, 0, Some(0), 6),
            0
        );

        let popup = TabGroupPopup::new(1, None, None).with_initial_scroll(PopupInitialScroll::Bottom);
        assert_eq!(popup.resolve_scroll_row(4, Some(0), 6), 4);
        // Subsequent layouts preserve the current scroll position unless clamped.
        assert_eq!(popup.resolve_scroll_row(2, Some(0), 6), 2);
    }

    #[test]
    fn a_press_on_a_group_stub_keeps_the_popup() {
        let stub = UIItemType::TabBar(TabBarItem::TabGroupStub {
            group_idx: 0,
            scroll_to_end: Some(true),
        });
        assert_eq!(press_on_popup(Some(&stub)), PressOnPopup::Keep);
    }
}
