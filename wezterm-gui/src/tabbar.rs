use crate::termwindow::{PaneInformation, TabInformation, UIItem, UIItemType};
use config::{ConfigHandle, TabBarColors};
use finl_unicode::grapheme_clusters::Graphemes;
use mlua::{FromLua, IntoLua};
use mux::tab::TabId;
use std::ops::Range;
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use termwiz::cell::{unicode_column_width, Cell, CellAttributes};
use termwiz::color::{AnsiColor, ColorAttribute, ColorSpec, SrgbaTuple};
use termwiz::escape::csi::Sgr;
use termwiz::escape::parser::Parser;
use termwiz::escape::{Action, ControlCode, CSI};
use termwiz::surface::SEQ_ZERO;
use termwiz_funcs::{format_as_escapes, truncate_right, FormatColor, FormatItem};
use wezterm_term::{Line, Progress};
use window::{IntegratedTitleButton, IntegratedTitleButtonAlignment, IntegratedTitleButtonStyle};

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_os = "macos", derive(serde::Serialize, serde::Deserialize))]
pub struct TabBarState {
    // The displayed order may already differ from a newer mux update.
    // Keep its identity map in the host alongside the hit rectangles.
    #[cfg_attr(target_os = "macos", serde(skip))]
    pub(crate) tab_ids: std::sync::Arc<[mux::tab::TabId]>,
    line: Line,
    items: Vec<TabEntry>,
    /// The groups folded into one item each, indexed by
    /// `TabBarItem::TabGroup::group_idx`.
    folded: Vec<FoldedTabGroup>,
    /// Index in the same tab list that supplied the group's members. Reading
    /// the mux again during layout could pair a new index with old titles.
    pub(crate) active_member_index: Option<usize>,
    /// When a tab shows the built-in indeterminate progress spinner, the instant
    /// at which the tab bar should be rebuilt to advance to the next frame;
    /// None when no spinner is visible.
    #[cfg_attr(target_os = "macos", serde(skip))]
    next_progress_frame_due: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", derive(serde::Serialize, serde::Deserialize))]
pub enum TabBarItem {
    None,
    /// The left status area of the given tab bar row, counting from 0.
    LeftStatus(usize),
    /// The right status area of the given tab bar row, counting from 0.
    RightStatus(usize),
    Tab {
        tab_idx: usize,
        active: bool,
    },
    /// A group of adjacent tabs drawn as one item; `active` when it holds
    /// the active tab.
    TabGroup {
        group_idx: usize,
        active: bool,
    },
    /// A collapsed overflow stub or folder cap inside an inline-expanded tab
    /// group. Clicking it opens the full group popup; `scroll_to_end` targets
    /// the start (`Some(false)`), end (`Some(true)`), or active tab (`None`).
    TabGroupStub {
        group_idx: usize,
        scroll_to_end: Option<bool>,
    },
    /// The item `command_overlay_tab` asks for; `active` while the window
    /// shows its command overlay.
    CommandOverlay {
        active: bool,
    },
    NewTabButton,
    WindowButton(IntegratedTitleButton),
}

/// A run of tabs a config asked to show as one item, with
/// `window:set_tab_groups`.
#[derive(Clone, Debug, PartialEq)]
pub struct TabGroupSpec {
    pub tabs: Vec<TabId>,
    pub label: String,
    /// Tabs of the group to name after the label, in order, each by its
    /// number and a glyph, such as a tab whose program waits for input.
    pub marks: Vec<TabGroupMark>,
    /// Text after the marks, such as a sign that some tab is busy.
    pub busy: Option<String>,
    /// Optional title background color for the folded group item, painted as
    /// tab fill or title text according to `fancy_tab_bar_style`.
    pub background: Option<SrgbaTuple>,
    /// Optional colors for the trailing deck layers behind the group item, in
    /// priority order (index 0 is the primary status painted on the front face
    /// when `background` is shown).
    pub strips: Vec<SrgbaTuple>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TabGroupMark {
    pub tab: TabId,
    pub glyph: String,
}

/// The number the tab bar draws for the tab at `tab_index`.
pub fn tab_number(tab_index: usize, zero_based: bool) -> usize {
    if zero_based {
        tab_index
    } else {
        tab_index + 1
    }
}

/// The parts of a folded group's text: its tab numbers, its label, its marks
/// (each a tab number and a glyph) and its busy text.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_os = "macos", derive(serde::Serialize, serde::Deserialize))]
pub struct GroupTitle {
    pub prefix: String,
    pub label: String,
    pub marks: Vec<String>,
    pub busy: Option<String>,
}

impl GroupTitle {
    /// The whole text, ` prefix label mark mark busy `.
    pub fn text(&self) -> String {
        self.compose(&self.label, self.marks.len(), true)
    }

    fn compose(&self, label: &str, marks: usize, busy: bool) -> String {
        let mut out = format!("{}{}", self.prefix, label);
        for mark in &self.marks[..marks] {
            out.push(' ');
            out.push_str(mark);
        }
        let dropped = self.marks.len() - marks;
        if dropped > 0 {
            out.push_str(&format!(" +{dropped}"));
        }
        if busy {
            if let Some(b) = &self.busy {
                out.push(' ');
                out.push_str(b);
            }
        }
        out.push(' ');
        out
    }

    /// The text in at most `cells` cells, cut so that the marks go last: the
    /// label shortens first, down to one character and an ellipsis; then the
    /// busy text goes; then marks go from the end, `+n` saying how many.
    /// The result is wider than `cells` when even the numbers, the shortest
    /// label and `+n` do not fit; a caller that must fit then cuts it.
    pub fn fit(&self, cells: usize) -> String {
        let width = |s: &str| unicode_column_width(s, None);
        let full = self.text();
        if width(&full) <= cells {
            return full;
        }
        let rest = width(&self.compose("", self.marks.len(), true));
        if rest + 2 <= cells {
            return self.compose(&shorten(&self.label, cells - rest), self.marks.len(), true);
        }
        let shortest = shorten(&self.label, 2);
        (0..=self.marks.len())
            .rev()
            .map(|marks| self.compose(&shortest, marks, false))
            .find(|text| width(text) <= cells)
            .unwrap_or_else(|| self.compose(&shortest, 0, false))
    }
}

/// `label` in at most `cells` cells, ending in an ellipsis when cut.
fn shorten(label: &str, cells: usize) -> String {
    if unicode_column_width(label, None) <= cells {
        return label.to_string();
    }
    format!("{}\u{2026}", truncate_right(label, cells.saturating_sub(1)))
}

/// A group drawn as one item: the tabs it holds, in tab order, each with the
/// title it would have in the bar.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_os = "macos", derive(serde::Serialize, serde::Deserialize))]
pub struct FoldedTabGroup {
    pub tabs: Range<usize>,
    /// The ids of the tabs in `tabs`, which name the group while tabs move.
    pub ids: Vec<TabId>,
    pub titles: Vec<Line>,
    /// The parts of the item's own text, for cutting it to a width.
    pub text: GroupTitle,
    /// Display label from the group's spec, used for inline expansion headers
    /// and collapsed neighbor stubs.
    pub label: String,
    /// Priority-ordered attention marks `(tab_idx, glyph)` for members of this
    /// group, used to surface hidden-tab marks on collapsed inline-expand stubs.
    pub marks: Vec<(usize, String)>,
    /// Colors for the trailing deck layers behind the group item, copied from
    /// the spec that folded it.
    pub strips: Vec<SrgbaTuple>,
}

/// Which side of an inline-expanded tab group a stub represents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StubDirection {
    Left,
    Right,
    Header,
}

/// The subrange of offsets within a `len`-tab group to show inline around
/// `active_offset`. `radius = None` shows all tabs; `Some(r)` shows up to
/// `2 * r + 1` tabs, borrowing slots inward from the opposite side when near
/// an edge so edge tabs stay as informative as middle tabs.
pub fn local_expand_window(
    len: usize,
    active_offset: usize,
    radius: Option<usize>,
) -> Range<usize> {
    if len == 0 {
        return 0..0;
    }
    let Some(rad) = radius else {
        return 0..len;
    };
    let active = active_offset.min(len - 1);
    let want = rad.saturating_mul(2).saturating_add(1).min(len);
    let mut start = active.saturating_sub(rad);
    let mut end = (active.saturating_add(rad).saturating_add(1)).min(len);
    while end - start < want {
        if start > 0 {
            start -= 1;
        } else if end < len {
            end += 1;
        } else {
            break;
        }
    }
    start..end
}

fn shorten_stub_label(label: &str, max_cells: usize) -> String {
    if unicode_column_width(label, None) <= max_cells {
        return label.to_string();
    }
    format!(
        "{}\u{2026}",
        truncate_right(label, max_cells.saturating_sub(1))
    )
}

/// Formats a collapsed stub or folder header label inside an inline-expanded
/// tab group. Hidden ranges keep up to `max_marks` priority-ordered attention
/// marks and append `+N` whenever additional marks are omitted so urgent
/// statuses are never silently dropped.
pub fn format_stub_label(
    label: Option<&str>,
    range: &Range<usize>,
    marks: &[(usize, &str)],
    max_marks: usize,
    dir: StubDirection,
    show_index: bool,
    zero_based: bool,
) -> String {
    let base = if zero_based { 0 } else { 1 };
    match dir {
        StubDirection::Header => {
            let short = shorten_stub_label(label.unwrap_or(""), 12);
            if short.is_empty() {
                " \u{25be} ".to_string()
            } else {
                format!(" {short} \u{25be} ")
            }
        }
        StubDirection::Left | StubDirection::Right => {
            let mut parts: Vec<String> = Vec::new();
            if dir == StubDirection::Left {
                parts.push("\u{25c0}".to_string());
                if let Some(lbl) = label.filter(|s| !s.is_empty()) {
                    parts.push(shorten_stub_label(lbl, 10));
                }
            }
            let shown = marks.len().min(max_marks);
            let dropped = marks.len().saturating_sub(shown);
            // When every hidden tab in `range` is already named by a displayed
            // indexed mark (e.g. a single marked tab `58✓`, or two marked tabs
            // `58! 59✓`), omit the leading index range so we never repeat `58 58✓`.
            let all_hidden_named_by_marks = show_index
                && !range.is_empty()
                && dropped == 0
                && shown > 0
                && range
                    .clone()
                    .all(|idx| marks[..shown].iter().any(|&(m, _)| m == idx));
            if !all_hidden_named_by_marks {
                if show_index && !range.is_empty() {
                    let first = range.start + base;
                    let last = range.end - 1 + base;
                    if first == last {
                        parts.push(format!("{first}"));
                    } else {
                        parts.push(format!("{first}\u{2013}{last}"));
                    }
                } else if !range.is_empty() {
                    parts.push(format!("+{}", range.len()));
                }
            }
            for &(tab_idx, glyph) in &marks[..shown] {
                if show_index {
                    parts.push(format!("{}{}", tab_idx + base, glyph));
                } else {
                    parts.push(glyph.to_string());
                }
            }
            if dropped > 0 {
                parts.push(format!("+{dropped}"));
            }
            if dir == StubDirection::Right {
                parts.push("\u{25b6}".to_string());
            }
            format!(" {} ", parts.join(" "))
        }
    }
}

impl FoldedTabGroup {
    /// The group's tabs as (tab index, active, entry the tab bar's element
    /// code draws).
    pub fn entries(&self, active_tab: Option<usize>) -> Vec<(usize, bool, TabEntry)> {
        self.tabs
            .clone()
            .zip(self.titles.iter())
            .map(|(tab_idx, title)| {
                let active = Some(tab_idx) == active_tab;
                let entry = TabEntry {
                    item: TabBarItem::Tab { tab_idx, active },
                    title: title.clone(),
                    x: 0,
                    width: title.len(),
                };
                (tab_idx, active, entry)
            })
            .collect()
    }
}

/// The groups that fold, as (index into `groups`, range of tab indices), in
/// tab order. A group folds when it names two or more of the tabs in
/// `tab_ids`, the window's tabs in order, and they are contiguous. A tab an
/// earlier folded group took is not taken again; an id not in the window is
/// ignored.
pub fn folded_ranges(groups: &[TabGroupSpec], tab_ids: &[TabId]) -> Vec<(usize, Range<usize>)> {
    let mut taken = vec![false; tab_ids.len()];
    let mut out = vec![];
    for (group_idx, group) in groups.iter().enumerate() {
        let mut idxs: Vec<usize> = group
            .tabs
            .iter()
            .filter_map(|id| tab_ids.iter().position(|t| t == id))
            .filter(|&idx| !taken[idx])
            .collect();
        idxs.sort_unstable();
        idxs.dedup();
        if idxs.len() < 2 {
            continue;
        }
        let range = idxs[0]..idxs[idxs.len() - 1] + 1;
        if range.len() != idxs.len() {
            continue;
        }
        for idx in range.clone() {
            taken[idx] = true;
        }
        out.push((group_idx, range));
    }
    out.sort_by_key(|(_, range)| range.start);
    out
}

/// The start of a folded group's item, before its label: a space, then the
/// numbers of the first and last tabs it holds, numbered as the tab bar
/// numbers tabs. A hint takes its cells (`hinted_title`).
fn tab_group_prefix(tabs: &Range<usize>, show_index: bool, zero_based: bool) -> String {
    if show_index {
        format!(
            " {}\u{2013}{}: ",
            tab_number(tabs.start, zero_based),
            tab_number(tabs.end - 1, zero_based)
        )
    } else {
        " ".to_string()
    }
}

/// The parts of a folded group's text: the numbers of the first and last
/// tabs it holds, then its label, then its marks, each the number of its tab
/// and its glyph, all numbered as the tab bar numbers tabs.
fn group_title(
    tabs: &Range<usize>,
    tab_ids: &[TabId],
    spec: &TabGroupSpec,
    show_index: bool,
    zero_based: bool,
) -> GroupTitle {
    let marks = spec
        .marks
        .iter()
        .filter_map(|mark| {
            let idx = tabs.clone().find(|&idx| tab_ids[idx] == mark.tab)?;
            Some(format!("{}{}", tab_number(idx, zero_based), mark.glyph))
        })
        .collect();
    GroupTitle {
        prefix: tab_group_prefix(tabs, show_index, zero_based),
        label: spec.label.clone(),
        marks,
        busy: spec.busy.clone(),
    }
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_os = "macos", derive(serde::Serialize, serde::Deserialize))]
pub struct TabEntry {
    pub item: TabBarItem,
    pub title: Line,
    x: usize,
    width: usize,
}

#[derive(Clone, Debug)]
struct TitleText {
    items: Vec<FormatItem>,
    len: usize,
    /// True when the built-in title path rendered an indeterminate spinner
    /// frame. A custom format-tab-title callback always leaves this false.
    has_indeterminate: bool,
}

/// The lua values that are identical for every `compute_tab_title` call made by
/// one `TabBarState::new`. Building them once and passing them down keeps
/// userdata creation proportional to tabs+panes rather than tabs*(tabs+panes).
/// The config is in here for the same reason: converting the whole `Config`
/// into a lua table costs more than the rest of a call put together, and a
/// rebuild calls `format-tab-title` twice per tab. Every call in one rebuild
/// is therefore handed the same config table.
struct TabTitleContext<'lua> {
    lua: &'lua mlua::Lua,
    tabs: mlua::Table<'lua>,
    panes: mlua::Table<'lua>,
    config: mlua::Value<'lua>,
}

fn call_format_tab_title(
    ctx: &TabTitleContext,
    tab: &TabInformation,
    hover: bool,
    tab_max_width: usize,
) -> Option<TitleText> {
    let lua = ctx.lua;
    match (|| -> anyhow::Result<Option<TitleText>> {
        let tabs = ctx.tabs.clone();
        let panes = ctx.panes.clone();
        // The config's own share of a rebuild: this callback runs once or
        // twice per tab, so it can outweigh the layout around it.
        let started = Instant::now();
        let v = config::lua::emit_sync_callback(
            lua,
            (
                "format-tab-title".to_string(),
                (
                    tab.clone(),
                    tabs,
                    panes,
                    ctx.config.clone(),
                    hover,
                    tab_max_width,
                ),
            ),
        );
        metrics::histogram!("gui.tabbar.lua.format_tab_title").record(started.elapsed());
        let v = v?;
        match &v {
            mlua::Value::Nil => Ok(None),
            mlua::Value::Table(_) => {
                let items = <Vec<FormatItem>>::from_lua(v, lua)?;

                let esc = format_as_escapes(items.clone())?;
                let line = parse_status_text(&esc, CellAttributes::default());

                Ok(Some(TitleText {
                    items,
                    len: line.len(),
                    has_indeterminate: false,
                }))
            }
            _ => {
                let s = String::from_lua(v, lua)?;
                let line = parse_status_text(&s, CellAttributes::default());
                Ok(Some(TitleText {
                    len: line.len(),
                    items: vec![FormatItem::Text(s)],
                    has_indeterminate: false,
                }))
            }
        }
    })() {
        Ok(s) => s,
        Err(err) => {
            log::warn!("format-tab-title: {}", err);
            None
        }
    }
}

/// pct is a percentage in the range 0-100.
/// We want to map it to one of the nerdfonts:
///
/// * `md-checkbox_blank_circle_outline` (0xf0130) for an empty circle
/// * `md_circle_slice_1..=7` (0xf0a9e ..= 0xf0aa4) for a partly filled
///   circle
/// * `md_circle_slice_8` (0xf0aa5) for a filled circle
///
/// We use an empty circle for values close to 0%, a filled circle for values
/// close to 100%, and a partly filled circle for the rest (roughly evenly
/// distributed).
fn pct_to_glyph(pct: u8) -> char {
    match pct {
        0..=5 => '\u{f0130}',    // empty circle
        6..=18 => '\u{f0a9e}',   // centered at 12 (slightly smaller than 12.5)
        19..=31 => '\u{f0a9f}',  // centered at 25
        32..=43 => '\u{f0aa0}',  // centered at 37.5
        44..=56 => '\u{f0aa1}',  // half-filled circle, centered at 50
        57..=68 => '\u{f0aa2}',  // centered at 62.5
        69..=81 => '\u{f0aa3}',  // centered at 75
        82..=94 => '\u{f0aa4}',  // centered at 88 (slightly larger than 87.5)
        95..=100 => '\u{f0aa5}', // filled circle
        // Any other value is mapped to a filled circle.
        _ => '\u{f0aa5}',
    }
}

/// How long each indeterminate progress spinner frame is shown before the next
/// is due.
const INDETERMINATE_SPINNER_INTERVAL: Duration = Duration::from_millis(100);

/// Reference instant for the indeterminate spinner. The displayed frame and its
/// next-due time are both derived from the elapsed time since this instant, so
/// they stay in step no matter when a repaint happens to rebuild the tab bar.
static SPINNER_EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Renders `value` as a braille cell whose lit dots count up in the cell's
/// reading order, down the left column then down the right column. Stepping
/// `value` through 0..=255 reproduces the `dots8Bit` animation of
/// https://github.com/sindresorhus/cli-spinners without a lookup table.
fn braille_counter(value: u8) -> char {
    // Unicode braille dot bit values in reading order: dots 1, 2, 3, 7 fill the
    // left column and dots 4, 5, 6, 8 the right column.
    const DOTS: [u32; 8] = [0x01, 0x02, 0x04, 0x40, 0x08, 0x10, 0x20, 0x80];
    let mut pattern = 0u32;
    for (bit, dot) in DOTS.iter().enumerate() {
        if value & (1 << bit) != 0 {
            pattern |= dot;
        }
    }
    char::from_u32(0x2800 + pattern).expect("braille pattern is a valid codepoint")
}

/// Returns the spinner glyph to show for the current moment, advancing one
/// frame per INDETERMINATE_SPINNER_INTERVAL. `seed` offsets the starting frame
/// so that tabs busy at the same time do not animate in lock step.
fn indeterminate_spinner_glyph(seed: u64) -> char {
    let elapsed = SPINNER_EPOCH.elapsed().as_millis() as u64;
    let interval = INDETERMINATE_SPINNER_INTERVAL.as_millis() as u64;
    // braille_counter wraps at 256, matching the animation's frame count.
    braille_counter((elapsed / interval + seed) as u8)
}

/// Returns the instant at which the spinner next advances a frame, snapped to
/// the frame grid measured from SPINNER_EPOCH. Because the result falls on a
/// grid boundary rather than a fixed offset from now, repeated rebuilds within
/// one frame all return the same instant and the animation advances steadily
/// even when unrelated repaints rebuild the tab bar in between.
fn next_spinner_frame_due() -> Instant {
    let interval = INDETERMINATE_SPINNER_INTERVAL.as_nanos();
    let elapsed = SPINNER_EPOCH.elapsed().as_nanos();
    let next_frame = elapsed / interval + 1;
    *SPINNER_EPOCH + Duration::from_nanos((next_frame * interval) as u64)
}

/// Scrambles a tab id into a spinner phase offset. Tab ids are usually handed
/// out sequentially, which would leave adjacent tabs only one frame apart; the
/// splitmix64 finalizer avalanches the low bits so their spinners spread across
/// the animation instead.
fn spinner_phase(tab_id: usize) -> u64 {
    let mut z = tab_id as u64;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    z ^ (z >> 31)
}

fn compute_tab_title(
    ctx: Option<&TabTitleContext>,
    tab: &TabInformation,
    config: &ConfigHandle,
    hover: bool,
    tab_max_width: usize,
) -> TitleText {
    let title = ctx.and_then(|ctx| call_format_tab_title(ctx, tab, hover, tab_max_width));

    match title {
        Some(title) => title,
        None => {
            let mut items = vec![];
            let mut len = 0;
            let mut has_indeterminate = false;

            if let Some(pane) = &tab.active_pane {
                let mut title = if tab.tab_title.is_empty() {
                    pane.title.clone()
                } else {
                    tab.tab_title.clone()
                };

                let classic_spacing = if config.use_fancy_tab_bar { "" } else { " " };
                if config.show_tab_index_in_tab_bar {
                    let index = format!(
                        "{classic_spacing}{}: ",
                        tab_number(tab.tab_index, config.tab_and_split_indices_are_zero_based)
                    );
                    len += unicode_column_width(&index, None);
                    items.push(FormatItem::Text(index));

                    title = format!("{}{classic_spacing}", title);
                }

                match pane.progress {
                    Progress::None => {}
                    Progress::Percentage(pct) | Progress::Error(pct) => {
                        let graphic = format!("{} ", pct_to_glyph(pct));
                        len += unicode_column_width(&graphic, None);
                        let color = if matches!(pane.progress, Progress::Percentage(_)) {
                            FormatItem::Foreground(FormatColor::AnsiColor(AnsiColor::Green))
                        } else {
                            FormatItem::Foreground(FormatColor::AnsiColor(AnsiColor::Red))
                        };
                        items.push(color);
                        items.push(FormatItem::Text(graphic));
                        items.push(FormatItem::Foreground(FormatColor::Default));
                    }
                    Progress::Indeterminate => {
                        has_indeterminate = true;
                        let graphic = format!(
                            "{} ",
                            indeterminate_spinner_glyph(spinner_phase(tab.tab_id))
                        );
                        len += unicode_column_width(&graphic, None);
                        items.push(FormatItem::Foreground(FormatColor::AnsiColor(
                            AnsiColor::Green,
                        )));
                        items.push(FormatItem::Text(graphic));
                        items.push(FormatItem::Foreground(FormatColor::Default));
                    }
                }

                // We have a preferred soft minimum on tab width to make it
                // easier to click on tab titles, but we'll still go below
                // this if there are too many tabs to fit the window at
                // this width.
                if !config.use_fancy_tab_bar {
                    while len + unicode_column_width(&title, None) < 5 {
                        title.push(' ');
                    }
                }

                len += unicode_column_width(&title, None);
                items.push(FormatItem::Text(title));
            } else {
                let title = " no pane ".to_string();
                len += unicode_column_width(&title, None);
                items.push(FormatItem::Text(title));
            };

            TitleText {
                len,
                items,
                has_indeterminate,
            }
        }
    }
}

fn is_tab_hover(mouse_x: Option<usize>, x: usize, tab_title_len: usize) -> bool {
    return mouse_x
        .map(|mouse_x| mouse_x >= x && mouse_x < x + tab_title_len)
        .unwrap_or(false);
}

impl TabBarState {
    pub fn default() -> Self {
        Self {
            tab_ids: Default::default(),
            line: Line::with_width(1, SEQ_ZERO),
            items: vec![TabEntry {
                item: TabBarItem::None,
                title: Line::from_text(" ", &CellAttributes::blank(), 1, None),
                x: 1,
                width: 1,
            }],
            folded: vec![],
            active_member_index: None,
            next_progress_frame_due: None,
        }
    }

    pub(crate) fn group_members(&self) -> impl Iterator<Item = (usize, &[TabId])> {
        self.folded.iter().map(|g| (g.tabs.start, g.ids.as_slice()))
    }

    pub fn folded(&self) -> &[FoldedTabGroup] {
        &self.folded
    }

    /// The index of the folded group holding tab `tab_id`, if one does.
    pub fn folded_group_of(&self, tab_id: TabId) -> Option<usize> {
        self.folded.iter().position(|g| g.ids.contains(&tab_id))
    }

    pub fn line(&self) -> &Line {
        &self.line
    }

    pub fn items(&self) -> &[TabEntry] {
        &self.items
    }

    pub fn next_progress_frame_due(&self) -> Option<Instant> {
        self.next_progress_frame_due
    }

    fn integrated_title_buttons(
        mouse_x: Option<usize>,
        x: &mut usize,
        config: &config::Config,
        items: &mut Vec<TabEntry>,
        line: &mut Line,
        colors: &TabBarColors,
    ) {
        let default_cell = if config.use_fancy_tab_bar {
            CellAttributes::default()
        } else {
            colors.new_tab().as_cell_attributes()
        };

        let default_cell_hover = if config.use_fancy_tab_bar {
            CellAttributes::default()
        } else {
            colors.new_tab_hover().as_cell_attributes()
        };

        let window_hide =
            parse_status_text(&config.tab_bar_style.window_hide, default_cell.clone());
        let window_hide_hover = parse_status_text(
            &config.tab_bar_style.window_hide_hover,
            default_cell_hover.clone(),
        );

        let window_maximize =
            parse_status_text(&config.tab_bar_style.window_maximize, default_cell.clone());
        let window_maximize_hover = parse_status_text(
            &config.tab_bar_style.window_maximize_hover,
            default_cell_hover.clone(),
        );

        let window_close =
            parse_status_text(&config.tab_bar_style.window_close, default_cell.clone());
        let window_close_hover = parse_status_text(
            &config.tab_bar_style.window_close_hover,
            default_cell_hover.clone(),
        );

        for button in &config.integrated_title_buttons {
            use IntegratedTitleButton as Button;
            let title = match button {
                Button::Hide => {
                    let hover = is_tab_hover(mouse_x, *x, window_hide_hover.len());

                    if hover {
                        &window_hide_hover
                    } else {
                        &window_hide
                    }
                }
                Button::Maximize => {
                    let hover = is_tab_hover(mouse_x, *x, window_maximize_hover.len());

                    if hover {
                        &window_maximize_hover
                    } else {
                        &window_maximize
                    }
                }
                Button::Close => {
                    let hover = is_tab_hover(mouse_x, *x, window_close_hover.len());

                    if hover {
                        &window_close_hover
                    } else {
                        &window_close
                    }
                }
            };

            line.append_line(title.to_owned(), SEQ_ZERO);

            let width = title.len();
            items.push(TabEntry {
                item: TabBarItem::WindowButton(*button),
                title: title.to_owned(),
                x: *x,
                width,
            });

            *x += width;
        }
    }

    /// Build a new tab bar from the current state
    /// mouse_x is some if the mouse is on the same row as the tab bar.
    /// title_width is the total number of cell columns in the window.
    /// window allows access to the tabs associated with the window.
    pub fn new(
        title_width: usize,
        mouse_x: Option<usize>,
        tab_info: &[TabInformation],
        pane_info: &[PaneInformation],
        colors: Option<&TabBarColors>,
        config: &ConfigHandle,
        left_status: &[String],
        right_status: &[String],
        groups: &[TabGroupSpec],
        command_overlay_shown: bool,
    ) -> Self {
        // Marshal every tab, every pane and the config into lua once here,
        // rather than once per compute_tab_title call below.
        let built = config::run_immediate_with_lua_config(|lua| {
            let ctx = match lua.as_deref() {
                Some(lua) => {
                    let started = Instant::now();
                    let ctx = TabTitleContext {
                        lua,
                        tabs: lua.create_sequence_from(tab_info.iter().cloned())?,
                        panes: lua.create_sequence_from(pane_info.iter().cloned())?,
                        config: (**config).clone().into_lua(lua)?,
                    };
                    metrics::histogram!("gui.tabbar.lua.setup").record(started.elapsed());
                    Some(ctx)
                }
                None => None,
            };
            Ok(Self::build(
                ctx.as_ref(),
                title_width,
                mouse_x,
                tab_info,
                colors,
                config,
                left_status,
                right_status,
                groups,
                command_overlay_shown,
            ))
        });

        match built {
            Ok(built) => built,
            Err(err) => {
                log::warn!("format-tab-title: {}", err);
                Self::build(
                    None,
                    title_width,
                    mouse_x,
                    tab_info,
                    colors,
                    config,
                    left_status,
                    right_status,
                    groups,
                    command_overlay_shown,
                )
            }
        }
    }

    fn build(
        title_ctx: Option<&TabTitleContext>,
        title_width: usize,
        mouse_x: Option<usize>,
        tab_info: &[TabInformation],
        colors: Option<&TabBarColors>,
        config: &ConfigHandle,
        left_status: &[String],
        right_status: &[String],
        groups: &[TabGroupSpec],
        command_overlay_shown: bool,
    ) -> Self {
        Self::build_with_title_fn(
            title_width,
            mouse_x,
            tab_info,
            colors,
            config,
            left_status,
            right_status,
            groups,
            command_overlay_shown,
            |tab, hover, max_width| compute_tab_title(title_ctx, tab, config, hover, max_width),
        )
    }

    fn build_with_title_fn<F>(
        title_width: usize,
        mouse_x: Option<usize>,
        tab_info: &[TabInformation],
        colors: Option<&TabBarColors>,
        config: &config::Config,
        left_status: &[String],
        right_status: &[String],
        groups: &[TabGroupSpec],
        command_overlay_shown: bool,
        mut resolve_title: F,
    ) -> Self
    where
        F: FnMut(&TabInformation, bool, usize) -> TitleText,
    {
        // Row 0 is the row the single-row tab bar has always had, and is the
        // only one the retro tab bar can draw. Any further rows exist only
        // when the fancy tab bar is showing more than one.
        let first = |v: &[String]| v.first().cloned().unwrap_or_default();
        let left_status_first = first(left_status);
        let right_status_first = first(right_status);
        let colors = colors.cloned().unwrap_or_else(TabBarColors::default);

        let active_cell_attrs = colors.active_tab().as_cell_attributes();
        let inactive_hover_attrs = colors.inactive_tab_hover().as_cell_attributes();
        let inactive_cell_attrs = colors.inactive_tab().as_cell_attributes();
        let new_tab_hover_attrs = colors.new_tab_hover().as_cell_attributes();
        let new_tab_attrs = colors.new_tab().as_cell_attributes();

        let new_tab = parse_status_text(
            &config.tab_bar_style.new_tab,
            if config.use_fancy_tab_bar {
                CellAttributes::default()
            } else {
                new_tab_attrs.clone()
            },
        );
        let new_tab_hover = parse_status_text(
            &config.tab_bar_style.new_tab_hover,
            if config.use_fancy_tab_bar {
                CellAttributes::default()
            } else {
                new_tab_hover_attrs.clone()
            },
        );

        let use_integrated_title_buttons = config
            .window_decorations
            .contains(window::WindowDecorations::INTEGRATED_BUTTONS);

        // We ultimately want to produce a line looking like this:
        // ` | tab1-title x | tab2-title x |  +      . - X `
        // Where the `+` sign will spawn a new tab (or show a context
        // menu with tab creation options) and the other three chars
        // are symbols representing minimize, maximize and close.

        // None when no tab is active, as while a command overlay covers the
        // tabs.
        let mut active_tab_no = None;

        let tab_titles: Vec<TitleText> = if config.show_tabs_in_tab_bar {
            tab_info
                .iter()
                .map(|tab| {
                    if tab.is_active {
                        active_tab_no = Some(tab.tab_index);
                    }
                    resolve_title(tab, false, config.tab_max_width)
                })
                .collect()
        } else {
            vec![]
        };
        let titles_len: usize = tab_titles.iter().map(|s| s.len).sum();
        let number_of_tabs = tab_titles.len();

        // The command_overlay_tab item: titled as the command palette titles
        // its command.
        let overlay_text = config.command_overlay_tab.as_ref().map(|overlay| {
            let label = overlay
                .label_for_palette()
                .unwrap_or_else(|| "Command overlay".to_string());
            if config.use_fancy_tab_bar {
                label
            } else {
                format!(" {label} ")
            }
        });
        let overlay_width = overlay_text
            .as_ref()
            .map(|text| parse_status_text(text, CellAttributes::default()).len())
            .unwrap_or(0);

        let available_cells = title_width
            .saturating_sub(number_of_tabs.saturating_sub(1) + new_tab.len() + overlay_width);
        let tab_width_max = if config.use_fancy_tab_bar || available_cells >= titles_len {
            // We can render each title with its full width
            usize::max_value()
        } else {
            // We need to clamp the length to balance them out
            available_cells / number_of_tabs
        }
        .min(config.tab_max_width);

        let mut line = Line::with_width(0, SEQ_ZERO);

        let mut x = 0;
        let mut items = vec![];
        let mut has_indeterminate_progress = false;

        let black_cell = Cell::blank_with_attrs(
            CellAttributes::default()
                .set_background(ColorSpec::TrueColor(*colors.background()))
                .clone(),
        );

        if use_integrated_title_buttons
            && config.integrated_title_button_style == IntegratedTitleButtonStyle::MacOsNative
            && config.use_fancy_tab_bar == false
            && config.tab_bar_at_bottom == false
        {
            for _ in 0..10 as usize {
                line.insert_cell(0, black_cell.clone(), title_width, SEQ_ZERO);
                x += 1;
            }
        }

        if use_integrated_title_buttons
            && config.integrated_title_button_style != IntegratedTitleButtonStyle::MacOsNative
            && config.integrated_title_button_alignment == IntegratedTitleButtonAlignment::Left
        {
            Self::integrated_title_buttons(mouse_x, &mut x, config, &mut items, &mut line, &colors);
        }

        let left_status_line = parse_status_text(&left_status_first, black_cell.attrs().clone());
        if left_status_line.len() > 0 {
            items.push(TabEntry {
                item: TabBarItem::LeftStatus(0),
                title: left_status_line.clone(),
                x,
                width: left_status_line.len(),
            });
            x += left_status_line.len();
            line.append_line(left_status_line, SEQ_ZERO);
        }

        if let Some(text) = &overlay_text {
            let width = overlay_width;
            let hover = !command_overlay_shown && is_tab_hover(mouse_x, x, width);
            let cell_attrs = if command_overlay_shown {
                &active_cell_attrs
            } else if hover {
                &inactive_hover_attrs
            } else {
                &inactive_cell_attrs
            };
            let title = parse_status_text(
                text,
                if config.use_fancy_tab_bar {
                    CellAttributes::default()
                } else {
                    cell_attrs.clone()
                },
            );
            items.push(TabEntry {
                item: TabBarItem::CommandOverlay {
                    active: command_overlay_shown,
                },
                title: title.clone(),
                x,
                width,
            });
            line.append_line(title, SEQ_ZERO);
            x += width;
        }

        let tab_ids: Vec<TabId> = tab_info.iter().map(|tab| tab.tab_id).collect();
        let fold = if tab_titles.is_empty() {
            vec![]
        } else {
            folded_ranges(groups, &tab_ids)
        };
        let mut folded = vec![];
        let mut fold_iter = fold.into_iter().peekable();
        let mut skip_until = 0;

        for (tab_idx, tab_title) in tab_titles.iter().enumerate() {
            if tab_idx < skip_until {
                continue;
            }
            if let Some((group_idx, range)) = fold_iter.next_if(|(_, range)| range.start == tab_idx)
            {
                // Every member's title was computed above, so format-tab-title
                // still runs for each tab; the popup lists them as drawn.
                let titles = range
                    .clone()
                    .map(|idx| {
                        let esc = format_as_escapes(tab_titles[idx].items.clone())
                            .expect("already parsed ok above");
                        parse_status_text(&esc, CellAttributes::default())
                    })
                    .collect();
                let group_text = group_title(
                    &range,
                    &tab_ids,
                    &groups[group_idx],
                    config.show_tab_index_in_tab_bar,
                    config.tab_and_split_indices_are_zero_based,
                );
                let text = group_text.text();
                let width_guess = unicode_column_width(&text, None).min(tab_width_max);
                let active = active_tab_no.map_or(false, |no| range.contains(&no));
                let hover = !active && is_tab_hover(mouse_x, x, width_guess);
                let cell_attrs = if active {
                    &active_cell_attrs
                } else if hover {
                    &inactive_hover_attrs
                } else {
                    &inactive_cell_attrs
                };
                let mut base_attrs = if config.use_fancy_tab_bar {
                    CellAttributes::default()
                } else {
                    cell_attrs.clone()
                };
                if let Some(bg) = groups[group_idx].background {
                    base_attrs.set_background(ColorAttribute::TrueColorWithDefaultFallback(bg));
                }
                let mut group_line = parse_status_text(&text, base_attrs.clone());
                let title = group_line.clone();
                if group_line.len() > tab_width_max {
                    // Cut so that the marks go last (`GroupTitle::fit`).
                    group_line = parse_status_text(&group_text.fit(tab_width_max), base_attrs);
                    if group_line.len() > tab_width_max {
                        group_line.resize(tab_width_max, SEQ_ZERO);
                    }
                }
                let width = group_line.len();
                items.push(TabEntry {
                    item: TabBarItem::TabGroup {
                        group_idx: folded.len(),
                        active,
                    },
                    title,
                    x,
                    width,
                });
                let marks = groups[group_idx]
                    .marks
                    .iter()
                    .filter_map(|mark| {
                        let idx = range.clone().find(|&idx| tab_ids[idx] == mark.tab)?;
                        Some((idx, mark.glyph.clone()))
                    })
                    .collect();
                folded.push(FoldedTabGroup {
                    tabs: range.clone(),
                    ids: tab_ids[range.clone()].to_vec(),
                    titles,
                    text: group_text,
                    label: groups[group_idx].label.clone(),
                    marks,
                    strips: groups[group_idx].strips.clone(),
                });
                line.append_line(group_line, SEQ_ZERO);
                x += width;
                skip_until = range.end;
                continue;
            }

            let tab_title_len = tab_title.len.min(tab_width_max);
            let active = active_tab_no == Some(tab_idx);
            let hover = !active && is_tab_hover(mouse_x, x, tab_title_len);

            // In fancy tab bar mode tab_width_max is always config.tab_max_width
            // and hover styling is painted at render time via Element::hover_colors,
            // so reusing the first-pass title avoids calling format-tab-title twice
            // per tab on every rebuild.
            let tab_title = if config.use_fancy_tab_bar {
                tab_title.clone()
            } else {
                // Recompute the title so that it factors in both the hover state
                // and the adjusted maximum tab width based on available space.
                resolve_title(&tab_info[tab_idx], hover, tab_title_len)
            };

            let cell_attrs = if active {
                &active_cell_attrs
            } else if hover {
                &inactive_hover_attrs
            } else {
                &inactive_cell_attrs
            };

            let tab_start_idx = x;

            has_indeterminate_progress |= tab_title.has_indeterminate;

            let esc = format_as_escapes(tab_title.items.clone()).expect("already parsed ok above");
            let mut tab_line = parse_status_text(
                &esc,
                if config.use_fancy_tab_bar {
                    CellAttributes::default()
                } else {
                    cell_attrs.clone()
                },
            );

            let title = tab_line.clone();
            if tab_line.len() > tab_width_max {
                tab_line.resize(tab_width_max, SEQ_ZERO);
            }

            let width = tab_line.len();

            items.push(TabEntry {
                item: TabBarItem::Tab { tab_idx, active },
                title,
                x: tab_start_idx,
                width,
            });

            line.append_line(tab_line, SEQ_ZERO);
            x += width;
        }

        // New tab button
        if config.show_new_tab_button_in_tab_bar {
            let hover = is_tab_hover(mouse_x, x, new_tab_hover.len());

            let new_tab_button = if hover { &new_tab_hover } else { &new_tab };

            let button_start = x;
            let width = new_tab_button.len();

            line.append_line(new_tab_button.clone(), SEQ_ZERO);

            items.push(TabEntry {
                item: TabBarItem::NewTabButton,
                title: new_tab_button.clone(),
                x: button_start,
                width,
            });

            x += width;
        }

        // Reserve place for integrated title buttons
        let title_width = if use_integrated_title_buttons
            && config.integrated_title_button_style != IntegratedTitleButtonStyle::MacOsNative
            && config.integrated_title_button_alignment == IntegratedTitleButtonAlignment::Right
        {
            let window_hide =
                parse_status_text(&config.tab_bar_style.window_hide, CellAttributes::default());
            let window_hide_hover = parse_status_text(
                &config.tab_bar_style.window_hide_hover,
                CellAttributes::default(),
            );

            let window_maximize = parse_status_text(
                &config.tab_bar_style.window_maximize,
                CellAttributes::default(),
            );
            let window_maximize_hover = parse_status_text(
                &config.tab_bar_style.window_maximize_hover,
                CellAttributes::default(),
            );
            let window_close = parse_status_text(
                &config.tab_bar_style.window_close,
                CellAttributes::default(),
            );
            let window_close_hover = parse_status_text(
                &config.tab_bar_style.window_close_hover,
                CellAttributes::default(),
            );

            let hide_len = window_hide.len().max(window_hide_hover.len());
            let maximize_len = window_maximize.len().max(window_maximize_hover.len());
            let close_len = window_close.len().max(window_close_hover.len());

            let mut width_to_reserve = 0;
            for button in &config.integrated_title_buttons {
                use IntegratedTitleButton as Button;
                let button_len = match button {
                    Button::Hide => hide_len,
                    Button::Maximize => maximize_len,
                    Button::Close => close_len,
                };
                width_to_reserve += button_len;
            }

            title_width.saturating_sub(width_to_reserve)
        } else {
            title_width
        };

        let status_space_available = title_width.saturating_sub(x);

        let mut right_status_line =
            parse_status_text(&right_status_first, black_cell.attrs().clone());
        items.push(TabEntry {
            item: TabBarItem::RightStatus(0),
            title: right_status_line.clone(),
            x,
            width: status_space_available,
        });

        while right_status_line.len() > status_space_available {
            right_status_line.remove_cell(0, SEQ_ZERO);
        }

        line.append_line(right_status_line, SEQ_ZERO);
        while line.len() < title_width {
            line.insert_cell(x, black_cell.clone(), title_width, SEQ_ZERO);
        }

        if use_integrated_title_buttons
            && config.integrated_title_button_style != IntegratedTitleButtonStyle::MacOsNative
            && config.integrated_title_button_alignment == IntegratedTitleButtonAlignment::Right
        {
            x = title_width;
            Self::integrated_title_buttons(mouse_x, &mut x, config, &mut items, &mut line, &colors);
        }

        // Status for the rows below the first. These have no place in `line`,
        // which is the single line the retro tab bar draws, so they are carried
        // as zero-width entries that only the fancy tab bar reads.
        for (row, status) in left_status.iter().enumerate().skip(1) {
            if status.is_empty() {
                continue;
            }
            items.push(TabEntry {
                item: TabBarItem::LeftStatus(row),
                title: parse_status_text(status, black_cell.attrs().clone()),
                x: 0,
                width: 0,
            });
        }
        for (row, status) in right_status.iter().enumerate().skip(1) {
            if status.is_empty() {
                continue;
            }
            items.push(TabEntry {
                item: TabBarItem::RightStatus(row),
                title: parse_status_text(status, black_cell.attrs().clone()),
                x: 0,
                width: 0,
            });
        }

        Self {
            tab_ids: tab_info.iter().map(|tab| tab.tab_id).collect(),
            line,
            items,
            folded,
            active_member_index: tab_info
                .iter()
                .find(|tab| tab.is_active)
                .map(|tab| tab.tab_index),
            next_progress_frame_due: has_indeterminate_progress.then(next_spinner_frame_due),
        }
    }

    pub fn compute_ui_items(&self, y: usize, cell_height: usize, cell_width: usize) -> Vec<UIItem> {
        let mut items = vec![];

        for entry in self.items.iter() {
            items.push(UIItem {
                x: entry.x * cell_width,
                width: entry.width * cell_width,
                y,
                height: cell_height,
                item_type: UIItemType::TabBar(entry.item),
            });
        }

        items
    }
}

pub fn parse_status_text(text: &str, default_cell: CellAttributes) -> Line {
    let mut pen = default_cell.clone();
    let mut cells = vec![];
    let mut ignoring = false;
    let mut print_buffer = String::new();

    fn flush_print(buf: &mut String, cells: &mut Vec<Cell>, pen: &CellAttributes) {
        for g in Graphemes::new(buf.as_str()) {
            let cell = Cell::new_grapheme(g, pen.clone(), None);
            let width = cell.width();
            cells.push(cell);
            for _ in 1..width {
                // Line/Screen expect double wide graphemes to be followed by a blank in
                // the next column position, otherwise we'll render incorrectly
                cells.push(Cell::blank_with_attrs(pen.clone()));
            }
        }
        buf.clear();
    }

    let mut parser = Parser::new();
    parser.parse(text.as_bytes(), |action| {
        if ignoring {
            return;
        }
        match action {
            Action::Print(c) => print_buffer.push(c),
            Action::PrintString(s) => print_buffer.push_str(&s),
            Action::Control(c) => {
                flush_print(&mut print_buffer, &mut cells, &pen);
                match c {
                    ControlCode::CarriageReturn | ControlCode::LineFeed => {
                        ignoring = true;
                    }
                    _ => {}
                }
            }
            Action::CSI(csi) => {
                flush_print(&mut print_buffer, &mut cells, &pen);
                match csi {
                    CSI::Sgr(sgr) => match sgr {
                        Sgr::Reset => pen = default_cell.clone(),
                        Sgr::Intensity(i) => {
                            pen.set_intensity(i);
                        }
                        Sgr::Underline(u) => {
                            pen.set_underline(u);
                        }
                        Sgr::Overline(o) => {
                            pen.set_overline(o);
                        }
                        Sgr::VerticalAlign(o) => {
                            pen.set_vertical_align(o);
                        }
                        Sgr::Blink(b) => {
                            pen.set_blink(b);
                        }
                        Sgr::Italic(i) => {
                            pen.set_italic(i);
                        }
                        Sgr::Inverse(inverse) => {
                            pen.set_reverse(inverse);
                        }
                        Sgr::Invisible(invis) => {
                            pen.set_invisible(invis);
                        }
                        Sgr::StrikeThrough(strike) => {
                            pen.set_strikethrough(strike);
                        }
                        Sgr::Foreground(col) => {
                            if let ColorSpec::Default = col {
                                pen.set_foreground(default_cell.foreground());
                            } else {
                                pen.set_foreground(col);
                            }
                        }
                        Sgr::Background(col) => {
                            if let ColorSpec::Default = col {
                                pen.set_background(default_cell.background());
                            } else {
                                pen.set_background(col);
                            }
                        }
                        Sgr::UnderlineColor(col) => {
                            pen.set_underline_color(col);
                        }
                        Sgr::Font(_) => {}
                    },
                    _ => {}
                }
            }
            Action::OperatingSystemCommand(_)
            | Action::DeviceControl(_)
            | Action::Esc(_)
            | Action::KittyImage(_)
            | Action::XtGetTcap(_)
            | Action::Sixel(_) => {
                flush_print(&mut print_buffer, &mut cells, &pen);
            }
        }
    });
    flush_print(&mut print_buffer, &mut cells, &pen);
    Line::from_cells(cells, SEQ_ZERO)
}

#[cfg(test)]
mod test {
    use super::*;
    use config::Config;

    fn spec(tabs: &[TabId], label: &str) -> TabGroupSpec {
        TabGroupSpec {
            tabs: tabs.to_vec(),
            label: label.to_string(),
            marks: vec![],
            busy: None,
            background: None,
            strips: vec![],
        }
    }

    fn title(marks: &[&str], busy: Option<&str>) -> GroupTitle {
        GroupTitle {
            prefix: " 5\u{2013}10: ".to_string(),
            label: "philemon".to_string(),
            marks: marks.iter().map(|m| m.to_string()).collect(),
            busy: busy.map(str::to_string),
        }
    }

    fn sample_tabs(count: usize) -> Vec<TabInformation> {
        (0..count)
            .map(|idx| TabInformation {
                tab_id: idx,
                tab_index: idx,
                is_active: idx == 0,
                is_last_active: false,
                active_pane: None,
                window_id: 0,
                tab_title: format!("tab-{idx}"),
            })
            .collect()
    }

    fn stub_title(tab: &TabInformation) -> TitleText {
        let text = format!(" {}: {} ", tab.tab_index + 1, tab.tab_title);
        TitleText {
            len: unicode_column_width(&text, None),
            items: vec![FormatItem::Text(text)],
            has_indeterminate: false,
        }
    }

    #[test]
    fn a_tab_number_counts_from_one_unless_indices_are_zero_based() {
        assert_eq!(tab_number(4, false), 5);
        assert_eq!(tab_number(4, true), 4);
    }

    #[test]
    fn a_group_title_names_its_marks_after_its_label() {
        assert_eq!(
            title(&["7!", "6\u{2713}", "8\u{25c6}"], Some("\u{25cc}")).text(),
            " 5\u{2013}10: philemon 7! 6\u{2713} 8\u{25c6} \u{25cc} "
        );
        assert_eq!(title(&[], None).text(), " 5\u{2013}10: philemon ");
    }

    #[test]
    fn a_group_title_that_fits_is_not_cut() {
        let t = title(&["7!"], None);
        assert_eq!(t.fit(100), t.text());
    }

    #[test]
    fn a_group_title_shortens_its_label_before_any_mark() {
        let t = title(&["7!", "6\u{2713}"], Some("\u{25cc}"));
        // prefix 7 cells, " 7! 6✓ ◌ " 9 cells: 16 cells leave 4 for the label.
        assert_eq!(
            t.fit(20),
            " 5\u{2013}10: phi\u{2026} 7! 6\u{2713} \u{25cc} "
        );
    }

    #[test]
    fn a_group_title_drops_busy_then_marks_from_the_end() {
        let t = title(&["7!", "6\u{2713}", "8\u{25c6}"], Some("\u{25cc}"));
        assert_eq!(t.fit(19), " 5\u{2013}10: p\u{2026} 7! 6\u{2713} 8\u{25c6} ");
        // Two marks and "+1" need 19 cells, so 18 keeps one mark.
        assert_eq!(t.fit(18), " 5\u{2013}10: p\u{2026} 7! +2 ");
        assert_eq!(t.fit(14), " 5\u{2013}10: p\u{2026} +3 ");
    }

    #[test]
    fn a_group_title_never_cuts_its_numbers_or_a_mark() {
        let t = title(&["7!", "6\u{2713}"], None);
        let tight = t.fit(3);
        assert!(tight.starts_with(" 5\u{2013}10: "));
        assert!(tight.contains(" +2"));
    }

    #[test]
    fn a_group_numbers_its_marks_as_the_bar_numbers_tabs() {
        let mut s = spec(&[11, 12, 13], "p");
        s.marks = vec![
            TabGroupMark {
                tab: 12,
                glyph: "!".to_string(),
            },
            TabGroupMark {
                tab: 99,
                glyph: "?".to_string(),
            },
        ];
        let ids = [10, 11, 12, 13];
        assert_eq!(
            group_title(&(1..4), &ids, &s, true, false).marks,
            vec!["3!"]
        );
        assert_eq!(group_title(&(1..4), &ids, &s, true, true).marks, vec!["2!"]);
        assert_eq!(
            group_title(&(1..4), &ids, &s, true, true).prefix,
            " 1\u{2013}3: "
        );
    }

    fn tab(tab_id: TabId, tab_index: usize, is_active: bool) -> TabInformation {
        TabInformation {
            tab_id,
            tab_index,
            is_active,
            is_last_active: false,
            active_pane: None,
            window_id: 0,
            tab_title: format!("t{tab_id}"),
        }
    }

    #[test]
    fn a_group_of_adjacent_tabs_folds() {
        let ids = [10, 11, 12, 13, 14];
        assert_eq!(
            folded_ranges(&[spec(&[12, 11], "p")], &ids),
            vec![(0, 1..3)]
        );
    }

    #[test]
    fn a_group_whose_tabs_are_apart_does_not_fold() {
        let ids = [10, 11, 12, 13];
        assert_eq!(folded_ranges(&[spec(&[10, 12], "p")], &ids), vec![]);
    }

    #[test]
    fn a_group_of_one_tab_does_not_fold() {
        let ids = [10, 11];
        assert_eq!(folded_ranges(&[spec(&[11], "p")], &ids), vec![]);
        assert_eq!(folded_ranges(&[spec(&[11, 11], "p")], &ids), vec![]);
    }

    #[test]
    fn a_tab_in_two_groups_belongs_to_the_first() {
        let ids = [10, 11, 12, 13];
        let groups = [spec(&[11, 12], "a"), spec(&[12, 13], "b")];
        assert_eq!(folded_ranges(&groups, &ids), vec![(0, 1..3)]);
    }

    #[test]
    fn ids_not_in_the_window_are_ignored() {
        let ids = [10, 11, 12];
        assert_eq!(
            folded_ranges(&[spec(&[99, 11, 12], "p")], &ids),
            vec![(0, 1..3)]
        );
    }

    #[test]
    fn folded_ranges_come_back_in_tab_order() {
        let ids = [10, 11, 12, 13, 14];
        let groups = [spec(&[13, 14], "late"), spec(&[10, 11], "early")];
        assert_eq!(folded_ranges(&groups, &ids), vec![(1, 0..2), (0, 3..5)]);
    }

    #[test]
    fn a_group_reads_its_first_and_last_tab_numbers() {
        let s = spec(&[11, 12, 13], "work");
        let ids = [10, 11, 12, 13];
        let text = |show, zero| group_title(&(1..4), &ids, &s, show, zero).text();
        assert_eq!(text(true, false), " 2\u{2013}4: work ");
        assert_eq!(text(true, true), " 1\u{2013}3: work ");
        assert_eq!(text(false, false), " work ");
    }

    #[test]
    fn the_bar_draws_a_folded_group_as_one_item_in_place_of_its_tabs() {
        let config = ConfigHandle::default_config();
        let tabs: Vec<TabInformation> = (0..6).map(|i| tab(10 + i, i as usize, i == 2)).collect();
        let bar = TabBarState::build(
            None,
            200,
            None,
            &tabs,
            None,
            &config,
            &[],
            &[],
            &[spec(&[11, 12, 13], "work")],
            false,
        );
        let kinds: Vec<TabBarItem> = bar
            .items()
            .iter()
            .map(|e| e.item)
            .filter(|i| matches!(i, TabBarItem::Tab { .. } | TabBarItem::TabGroup { .. }))
            .collect();
        assert_eq!(
            kinds,
            vec![
                TabBarItem::Tab {
                    tab_idx: 0,
                    active: false
                },
                TabBarItem::TabGroup {
                    group_idx: 0,
                    active: true
                },
                TabBarItem::Tab {
                    tab_idx: 4,
                    active: false
                },
                TabBarItem::Tab {
                    tab_idx: 5,
                    active: false
                },
            ]
        );
        let group = &bar.folded()[0];
        assert_eq!(group.tabs, 1..4);
        assert_eq!(group.titles.len(), 3);
        let text = bar
            .items()
            .iter()
            .find(|e| matches!(e.item, TabBarItem::TabGroup { .. }))
            .map(|e| e.title.as_str().to_string())
            .unwrap();
        assert_eq!(text, " 2\u{2013}4: work ");
    }

    #[test]
    fn a_group_not_folding_leaves_every_tab_in_the_bar() {
        let config = ConfigHandle::default_config();
        let tabs: Vec<TabInformation> = (0..4).map(|i| tab(10 + i, i as usize, false)).collect();
        let bar = TabBarState::build(
            None,
            200,
            None,
            &tabs,
            None,
            &config,
            &[],
            &[],
            &[spec(&[10, 12], "apart")],
            false,
        );
        let tabs_drawn = bar
            .items()
            .iter()
            .filter(|e| matches!(e.item, TabBarItem::Tab { .. }))
            .count();
        assert_eq!(tabs_drawn, 4);
        assert!(bar.folded().is_empty());
    }

    #[test]
    fn a_group_background_paints_every_cell_of_its_title() {
        config::designate_this_as_the_main_thread();
        let config = ConfigHandle::default_config();
        let tabs: Vec<TabInformation> = (0..4).map(|i| tab(10 + i, i as usize, false)).collect();
        let tint: SrgbaTuple = "#241b3d".parse().unwrap();
        let mut tinted = spec(&[10, 11], "busy");
        tinted.background = Some(tint);
        let plain = spec(&[12, 13], "idle");
        let bar = TabBarState::new(
            200,
            None,
            &tabs,
            &[],
            None,
            &config,
            &[],
            &[],
            &[tinted, plain],
            false,
        );
        let groups: Vec<&TabEntry> = bar
            .items()
            .iter()
            .filter(|e| matches!(e.item, TabBarItem::TabGroup { .. }))
            .collect();
        assert_eq!(groups.len(), 2);
        let expected = ColorAttribute::TrueColorWithDefaultFallback(tint);
        assert!(groups[0]
            .title
            .visible_cells()
            .all(|cell| cell.attrs().background() == expected));
        assert!(groups[1]
            .title
            .visible_cells()
            .all(|cell| cell.attrs().background() == ColorAttribute::Default));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_folded_group_renders_with_the_active_index_of_its_own_tab_list() {
        config::designate_this_as_the_main_thread();
        let config = ConfigHandle::default_config();
        let tabs: Vec<TabInformation> = (0..4).map(|i| tab(101 + i, i as usize, i == 2)).collect();
        let mut group = spec(&[102, 103, 104], "tools");
        group.strips = vec!["#105090".parse().unwrap()];
        group.marks = vec![TabGroupMark {
            tab: 103,
            glyph: "◆".into(),
        }];
        let bar = TabBarState::new(200, None, &tabs, &[], None, &config, &[], &[], &[group], false);
        let encoded = serde_json::to_vec(&bar.folded()[0]).unwrap();
        let recovered: FoldedTabGroup = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(recovered, bar.folded()[0]);
        let active: Vec<_> = recovered
            .entries(bar.active_member_index)
            .into_iter()
            .filter_map(|(idx, active, _)| active.then_some(idx))
            .collect();
        assert_eq!(active, vec![2]);
    }

    #[test]
    fn a_group_strips_are_carried_onto_its_folded_group() {
        config::designate_this_as_the_main_thread();
        let config = ConfigHandle::default_config();
        let tabs: Vec<TabInformation> = (0..4).map(|i| tab(10 + i, i as usize, false)).collect();
        let green: SrgbaTuple = "#289171".parse().unwrap();
        let purple: SrgbaTuple = "#8552D6".parse().unwrap();
        let mut mixed = spec(&[10, 11], "club");
        mixed.strips = vec![green, purple];
        let idle = spec(&[12, 13], "idle");
        let bar = TabBarState::new(
            200,
            None,
            &tabs,
            &[],
            None,
            &config,
            &[],
            &[],
            &[mixed, idle],
            false,
        );
        assert_eq!(bar.folded().len(), 2);
        assert_eq!(bar.folded()[0].strips, vec![green, purple]);
        assert!(bar.folded()[1].strips.is_empty());
    }

    #[test]
    fn fancy_tab_bar_computes_each_tab_title_once() {
        let mut config = Config::default_config();
        config.use_fancy_tab_bar = true;
        let tabs = sample_tabs(3);
        let mut calls = 0usize;

        let state = TabBarState::build_with_title_fn(
            120,
            Some(12),
            &tabs,
            None,
            &config,
            &[],
            &[],
            &[],
            false,
            |tab, _hover, _max_width| {
                calls += 1;
                stub_title(tab)
            },
        );

        assert_eq!(calls, 3);
        let drawn: Vec<String> = state
            .items()
            .iter()
            .filter(|entry| matches!(entry.item, TabBarItem::Tab { .. }))
            .map(|entry| entry.title.as_str().to_string())
            .collect();
        assert_eq!(drawn, vec![" 1: tab-0 ", " 2: tab-1 ", " 3: tab-2 "]);
    }

    #[test]
    fn retro_tab_bar_runs_width_and_hover_passes() {
        let mut config = Config::default_config();
        config.use_fancy_tab_bar = false;
        let tabs = sample_tabs(3);
        let mut calls = 0usize;
        let mut saw_hover = false;

        let _state = TabBarState::build_with_title_fn(
            120,
            Some(12),
            &tabs,
            None,
            &config,
            &[],
            &[],
            &[],
            false,
            |tab, hover, _max_width| {
                calls += 1;
                saw_hover |= hover;
                stub_title(tab)
            },
        );

        assert_eq!(calls, 6);
        assert!(saw_hover);
    }
}

#[cfg(test)]
mod command_overlay_test {
    use super::*;
    use config::keyassignment::SpawnCommand;
    use config::Config;

    fn tabs(active: Option<usize>) -> Vec<TabInformation> {
        (0..3)
            .map(|idx| TabInformation {
                tab_id: idx,
                tab_index: idx,
                is_active: Some(idx) == active,
                is_last_active: false,
                active_pane: None,
                window_id: 0,
                tab_title: format!("tab-{idx}"),
            })
            .collect()
    }

    fn active_tabs(tabs: &[TabInformation]) -> Vec<usize> {
        let config = ConfigHandle::default_config();
        TabBarState::new(200, None, tabs, &[], None, &config, &[], &[], &[], false)
            .items()
            .iter()
            .filter_map(|entry| match entry.item {
                TabBarItem::Tab {
                    tab_idx,
                    active: true,
                } => Some(tab_idx),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_bar_draws_no_tab_active_when_none_is() {
        config::designate_this_as_the_main_thread();
        assert_eq!(active_tabs(&tabs(Some(1))), vec![1]);
        assert_eq!(active_tabs(&tabs(None)), Vec::<usize>::new());
    }

    fn bar(config: &ConfigHandle, shown: bool) -> TabBarState {
        TabBarState::new(
            200,
            None,
            &tabs(Some(1)),
            &[],
            None,
            config,
            &[],
            &[],
            &[],
            shown,
        )
    }

    fn overlay_items(bar: &TabBarState) -> Vec<(usize, bool, String)> {
        bar.items()
            .iter()
            .enumerate()
            .filter_map(|(i, entry)| match entry.item {
                TabBarItem::CommandOverlay { active } => {
                    Some((i, active, entry.title.as_str().trim().to_string()))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn command_overlay_tab_is_one_item_before_the_tabs_and_lit_while_shown() {
        config::designate_this_as_the_main_thread();
        let mut with_tab = Config::default_config();
        with_tab.command_overlay_tab = Some(SpawnCommand {
            label: Some("\u{d8}".to_string()),
            args: Some(vec!["top".to_string()]),
            ..Default::default()
        });
        let config = ConfigHandle::from_config(with_tab);

        let hidden = bar(&config, false);
        let first_tab = hidden
            .items()
            .iter()
            .position(|entry| matches!(entry.item, TabBarItem::Tab { .. }))
            .unwrap();
        assert_eq!(
            overlay_items(&hidden),
            vec![(first_tab - 1, false, "\u{d8}".to_string())]
        );

        let shown = bar(&config, true);
        assert_eq!(overlay_items(&shown).len(), 1);
        assert!(overlay_items(&shown)[0].1);

        let without = bar(&ConfigHandle::default_config(), false);
        assert!(overlay_items(&without).is_empty());
    }
    #[test]
    fn command_overlay_tab_without_a_label_is_titled_by_its_args() {
        config::designate_this_as_the_main_thread();
        let mut with_tab = Config::default_config();
        with_tab.command_overlay_tab = Some(SpawnCommand {
            args: Some(vec!["htop".to_string(), "-d".to_string(), "5".to_string()]),
            ..Default::default()
        });
        let bar = bar(&ConfigHandle::from_config(with_tab), false);
        assert_eq!(overlay_items(&bar)[0].2, "htop -d 5");
    }

    #[test]
    fn the_retro_bar_leaves_room_for_command_overlay_tab() {
        config::designate_this_as_the_main_thread();
        let mut with_tab = Config::default_config();
        with_tab.use_fancy_tab_bar = false;
        with_tab.command_overlay_tab = Some(SpawnCommand {
            // Longer than the slack the bar keeps for tab separators.
            label: Some("a-long-command-overlay-label".to_string()),
            ..Default::default()
        });
        let config = ConfigHandle::from_config(with_tab);
        let many: Vec<TabInformation> = (0..8)
            .map(|idx| TabInformation {
                tab_id: idx,
                tab_index: idx,
                is_active: idx == 0,
                is_last_active: false,
                active_pane: None,
                window_id: 0,
                tab_title: format!("a-long-tab-title-{idx}"),
            })
            .collect();
        let width = 60;
        let bar = TabBarState::new(width, None, &many, &[], None, &config, &[], &[], &[], false);
        let end = bar
            .items()
            .iter()
            .map(|entry| entry.x + entry.width)
            .max()
            .unwrap();
        assert!(end <= width, "items end at {}, past {}", end, width);
    }

    #[test]
    fn local_expand_window_centers_and_borrows_slots_at_edges() {
        assert_eq!(local_expand_window(0, 0, Some(1)), 0..0);
        assert_eq!(local_expand_window(3, 1, None), 0..3);
        // Middle of 14-tab group with radius 2 -> 5 centered tabs.
        assert_eq!(local_expand_window(14, 7, Some(2)), 5..10);
        // Start edge borrows rightward so 5 tabs still show.
        assert_eq!(local_expand_window(14, 0, Some(2)), 0..5);
        assert_eq!(local_expand_window(14, 1, Some(2)), 0..5);
        // End edge borrows leftward so 5 tabs still show.
        assert_eq!(local_expand_window(14, 13, Some(2)), 9..14);
        assert_eq!(local_expand_window(14, 12, Some(2)), 9..14);
        // Radius 0 shows only the active tab.
        assert_eq!(local_expand_window(14, 6, Some(0)), 6..7);
        // Radius larger than group clamps to whole group.
        assert_eq!(local_expand_window(3, 1, Some(2)), 0..3);
    }

    #[test]
    fn format_stub_label_preserves_marks_and_overflow_count() {
        assert_eq!(
            format_stub_label(
                Some("viterm"),
                &(0..0),
                &[],
                2,
                StubDirection::Header,
                true,
                false
            ),
            " viterm \u{25be} "
        );
        assert_eq!(
            format_stub_label(
                Some("glass-bead-game"),
                &(1..7),
                &[(4, "!"), (5, "\u{2713}"), (6, "\u{2691}")],
                2,
                StubDirection::Left,
                true,
                false,
            ),
            " \u{25c0} glass-bea\u{2026} 2\u{2013}7 5! 6\u{2713} +1 "
        );
        // Single hidden tab renders as one number rather than a redundant range.
        assert_eq!(
            format_stub_label(None, &(14..15), &[], 2, StubDirection::Right, true, false),
            " 15 \u{25b6} "
        );
        // Single hidden tab with a displayed indexed mark drops the duplicate bare index.
        assert_eq!(
            format_stub_label(
                None,
                &(57..58),
                &[(57, "\u{2713}")],
                2,
                StubDirection::Right,
                true,
                false,
            ),
            " 58\u{2713} \u{25b6} "
        );
        assert_eq!(
            format_stub_label(
                Some("viterm"),
                &(55..56),
                &[(55, "!")],
                2,
                StubDirection::Left,
                true,
                false,
            ),
            " \u{25c0} viterm 56! "
        );
        // Two hidden tabs both covered by displayed marks drop the redundant range;
        // when one tab has no mark, the full range stays so hidden tabs stay accounted for.
        assert_eq!(
            format_stub_label(
                None,
                &(57..59),
                &[(57, "!"), (58, "\u{2713}")],
                2,
                StubDirection::Right,
                true,
                false,
            ),
            " 58! 59\u{2713} \u{25b6} "
        );
        assert_eq!(
            format_stub_label(
                None,
                &(57..59),
                &[(57, "!")],
                2,
                StubDirection::Right,
                true,
                false,
            ),
            " 58\u{2013}59 58! \u{25b6} "
        );
        // Zero-based indexing and hidden tab numbers.
        assert_eq!(
            format_stub_label(
                None,
                &(0..3),
                &[(1, "!")],
                2,
                StubDirection::Right,
                true,
                true
            ),
            " 0\u{2013}2 1! \u{25b6} "
        );
        assert_eq!(
            format_stub_label(
                None,
                &(0..3),
                &[(1, "!")],
                2,
                StubDirection::Right,
                false,
                false
            ),
            " +3 ! \u{25b6} "
        );
    }
}
