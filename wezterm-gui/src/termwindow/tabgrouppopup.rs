//! The popup a folded tab group opens: the tabs the group holds, drawn as
//! the tab bar draws tabs, floating over the panes next to the group's item.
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
use mux::tab::TabId;
use std::cell::{Ref, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use wezterm_term::{KeyCode, KeyModifiers, MouseEvent};

pub struct TabGroupPopup {
    /// A tab of the group the popup lists. Tab indices change when tabs
    /// move; the id names the group for as long as the tab is in it.
    pub tab_id: TabId,
    /// When true (opened by clicking a folded group in the tab bar after
    /// activating its last-active tab), the active pane renders unfocused and
    /// plain typing keys are swallowed until the user picks a sibling, presses
    /// Escape, or clicks the pane.
    pub unfocus_pane: bool,
    elements: RefCell<Vec<ComputedElement>>,
}

impl TabGroupPopup {
    pub fn new(tab_id: TabId) -> Self {
        Self {
            tab_id,
            unfocus_pane: false,
            elements: RefCell::new(vec![]),
        }
    }

    pub fn with_unfocused_pane(mut self, unfocus_pane: bool) -> Self {
        self.unfocus_pane = unfocus_pane;
        self
    }

    pub fn set_elements(&self, elements: Vec<ComputedElement>) {
        *self.elements.borrow_mut() = elements;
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

    /// Escape closes the popup. When `unfocus_pane` is set, plain keys are
    /// swallowed so typing cannot reach the unfocused preview pane; Cmd/Ctrl/Alt
    /// keys still pass on to key bindings.
    fn key_down(
        &self,
        key: KeyCode,
        mods: KeyModifiers,
        term_window: &mut TermWindow,
    ) -> anyhow::Result<bool> {
        match (key, mods) {
            (KeyCode::Escape, KeyModifiers::NONE) => {
                term_window.close_tab_group_popup();
                Ok(true)
            }
            (ref k, m) if should_swallow_key(self.unfocus_pane, k, m) => Ok(true),
            _ => Ok(false),
        }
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
        | Some(UIItemType::TabBar(TabBarItem::TabGroup { .. })) => PressOnPopup::Keep,
        Some(UIItemType::TabBar(_)) | Some(UIItemType::CloseTab(_)) => PressOnPopup::CloseAndAct,
        _ => PressOnPopup::CloseOnly,
    }
}

/// Where the popup's top left corner goes, in window pixels: centred on the
/// item it opened from, snapped to whole pixels, kept `margin` pixels inside
/// the window, and `gap` pixels past the item on the side away from the window
/// edge the tab bar sits on.
pub fn popup_origin(
    item: euclid::default::Rect<f32>,
    popup: euclid::default::Size2D<f32>,
    window_width: f32,
    bar_at_bottom: bool,
    gap: f32,
    margin: f32,
) -> euclid::default::Point2D<f32> {
    let centre = item.origin.x + item.size.width / 2.;
    let min_x = margin.ceil();
    let max_x = (window_width - popup.width - margin).floor().max(min_x);
    let x = (centre - popup.width / 2.).floor().clamp(min_x, max_x);
    let y = if bar_at_bottom {
        item.origin.y - gap - popup.height
    } else {
        item.origin.y + item.size.height + gap
    };
    euclid::point2(x, y.max(0.).floor())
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
            true,
            8.,
            4.,
        );
        assert_eq!(o, euclid::point2(500., 852.));
    }

    #[test]
    fn a_popup_under_a_top_bar_sits_below_its_item() {
        let o = popup_origin(
            rect(600., 0., 100., 30.),
            euclid::size2(300., 40.),
            1440.,
            false,
            8.,
            4.,
        );
        assert_eq!(o, euclid::point2(500., 38.));
    }

    #[test]
    fn a_popup_near_an_edge_stays_inside_the_window() {
        let right = popup_origin(
            rect(1400., 900., 40., 30.),
            euclid::size2(300., 40.),
            1440.,
            true,
            8.,
            4.,
        );
        assert_eq!(right.x, 1136.);
        let left = popup_origin(
            rect(0., 900., 40., 30.),
            euclid::size2(300., 40.),
            1440.,
            true,
            8.,
            4.,
        );
        assert_eq!(left.x, 4.);
    }

    #[test]
    fn a_popup_wider_than_the_window_starts_at_its_margin() {
        let o = popup_origin(
            rect(100., 900., 40., 30.),
            euclid::size2(2000., 40.),
            1440.,
            true,
            8.,
            4.,
        );
        assert_eq!(o.x, 4.);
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
            true,
            8.,
            4.,
        );
        assert_eq!(odd_item, euclid::point2(500., 852.));

        // Even item width against odd popup width also produces a .5 centre before snapping.
        let odd_popup = popup_origin(
            rect(600., 900., 100., 30.),
            euclid::size2(301., 40.),
            1440.,
            true,
            8.,
            4.,
        );
        assert_eq!(odd_popup, euclid::point2(499., 852.));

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
}
