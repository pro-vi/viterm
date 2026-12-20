//! A centered, stylable modal picker driven from Lua (`window:show_picker`).
//!
//! Renders over the terminal panes with a dimmed scrim while leaving the tab
//! bar visible, supports fuzzy filtering with prefix ghost completion,
//! selectable rows with expandable detail lines, theme-native shapes
//! (rounded, slanted, square), colored status pip bars, custom key bindings,
//! and in-place replacement for multi-level drill-down or live updates.
use crate::customglyph::{BlockAlpha, BlockCoord, Poly, PolyCommand, PolyStyle};
use crate::overlay::selector::{matcher_pattern, MATCHER};
use crate::termwindow::box_model::*;
use crate::termwindow::modal::Modal;
use crate::termwindow::render::corners::{
    BOTTOM_LEFT_ROUNDED_CORNER, BOTTOM_RIGHT_ROUNDED_CORNER, TOP_LEFT_ROUNDED_CORNER,
    TOP_RIGHT_ROUNDED_CORNER,
};
use crate::termwindow::{DimensionContext, TermWindow, UIItemType};
use crate::utilsprites::RenderMetrics;
use config::keyassignment::KeyAssignment;
use config::{DeferredKeyCode, Dimension, KeyMapPreference, RgbaColor, TextStyle};
use luahelper::impl_lua_conversion_dynamic;
use nucleo_matcher::Utf32Str;
use std::cell::{Ref, RefCell};
use std::rc::Rc;
use termwiz_funcs::truncate_right;
use wezterm_dynamic::{FromDynamic, ToDynamic};
use wezterm_font::LoadedFont;
use wezterm_term::{KeyCode, KeyModifiers, MouseEvent};
use window::color::LinearRgba;
use window::Modifiers;

const SLANT_TOP_LEFT: &[Poly] = &[Poly {
    path: &[
        PolyCommand::MoveTo(BlockCoord::One, BlockCoord::Zero),
        PolyCommand::LineTo(BlockCoord::One, BlockCoord::One),
        PolyCommand::LineTo(BlockCoord::Zero, BlockCoord::One),
        PolyCommand::Close,
    ],
    intensity: BlockAlpha::Full,
    style: PolyStyle::Fill,
}];

const SLANT_BOTTOM_RIGHT: &[Poly] = &[Poly {
    path: &[
        PolyCommand::MoveTo(BlockCoord::Zero, BlockCoord::Zero),
        PolyCommand::LineTo(BlockCoord::One, BlockCoord::Zero),
        PolyCommand::LineTo(BlockCoord::Zero, BlockCoord::One),
        PolyCommand::Close,
    ],
    intensity: BlockAlpha::Full,
    style: PolyStyle::Fill,
}];

pub(super) const SOLID_RECT_POLY: &[Poly] = &[Poly {
    path: &[
        PolyCommand::MoveTo(BlockCoord::Zero, BlockCoord::Zero),
        PolyCommand::LineTo(BlockCoord::One, BlockCoord::Zero),
        PolyCommand::LineTo(BlockCoord::One, BlockCoord::One),
        PolyCommand::LineTo(BlockCoord::Zero, BlockCoord::One),
        PolyCommand::Close,
    ],
    intensity: BlockAlpha::Full,
    style: PolyStyle::Fill,
}];

const ROUNDED_PIP_POLY: &[Poly] = &[Poly {
    path: &[
        PolyCommand::MoveTo(BlockCoord::Zero, BlockCoord::Frac(1, 6)),
        PolyCommand::QuadTo {
            control: (BlockCoord::Zero, BlockCoord::Zero),
            to: (BlockCoord::Frac(1, 2), BlockCoord::Zero),
        },
        PolyCommand::QuadTo {
            control: (BlockCoord::One, BlockCoord::Zero),
            to: (BlockCoord::One, BlockCoord::Frac(1, 6)),
        },
        PolyCommand::LineTo(BlockCoord::One, BlockCoord::Frac(5, 6)),
        PolyCommand::QuadTo {
            control: (BlockCoord::One, BlockCoord::One),
            to: (BlockCoord::Frac(1, 2), BlockCoord::One),
        },
        PolyCommand::QuadTo {
            control: (BlockCoord::Zero, BlockCoord::One),
            to: (BlockCoord::Zero, BlockCoord::Frac(5, 6)),
        },
        PolyCommand::Close,
    ],
    intensity: BlockAlpha::Full,
    style: PolyStyle::Fill,
}];

const SLANT_PIP_POLY: &[Poly] = &[Poly {
    path: &[
        PolyCommand::MoveTo(BlockCoord::Frac(1, 3), BlockCoord::Zero),
        PolyCommand::LineTo(BlockCoord::One, BlockCoord::Zero),
        PolyCommand::LineTo(BlockCoord::Frac(2, 3), BlockCoord::One),
        PolyCommand::LineTo(BlockCoord::Zero, BlockCoord::One),
        PolyCommand::Close,
    ],
    intensity: BlockAlpha::Full,
    style: PolyStyle::Fill,
}];

pub(super) const SEARCH_ICON_POLY: &[Poly] = &[
    Poly {
        path: &[PolyCommand::Circle {
            center: (BlockCoord::Frac(7, 16), BlockCoord::Frac(7, 16)),
            radius: BlockCoord::Frac(5, 16),
        }],
        intensity: BlockAlpha::Full,
        style: PolyStyle::Outline,
    },
    Poly {
        path: &[
            PolyCommand::MoveTo(BlockCoord::Frac(11, 16), BlockCoord::Frac(11, 16)),
            PolyCommand::LineTo(BlockCoord::Frac(15, 16), BlockCoord::Frac(15, 16)),
        ],
        intensity: BlockAlpha::Full,
        style: PolyStyle::Outline,
    },
];

#[derive(Debug, Clone, PartialEq, FromDynamic, ToDynamic)]
pub struct PickerPip {
    pub color: RgbaColor,
    pub height: Option<f32>,
    #[dynamic(default)]
    pub quiet: bool,
}

#[derive(Debug, Clone, PartialEq, FromDynamic, ToDynamic)]
pub struct PickerFooterHint {
    pub key: String,
    pub label: String,
    pub color: Option<RgbaColor>,
    pub key_color: Option<RgbaColor>,
}

#[derive(Debug, Clone, Default, PartialEq, FromDynamic, ToDynamic)]
pub struct PickerSubItem {
    pub id: Option<String>,
    pub text: String,
    pub prefix: Option<String>,
    pub prefix_color: Option<RgbaColor>,
    pub tag: Option<String>,
    pub right_tag: Option<String>,
    pub right_tag_color: Option<RgbaColor>,
    pub right: Option<String>,
    pub footer_left: Option<Vec<PickerFooterHint>>,
}

#[derive(Debug, Clone, Default, PartialEq, FromDynamic, ToDynamic)]
pub struct PickerItem {
    pub id: Option<String>,
    pub label: String,
    pub search_text: Option<String>,
    pub scope_text: Option<String>,
    #[dynamic(default)]
    pub sub_items: Vec<PickerSubItem>,
    pub tag: Option<String>,
    pub tag_color: Option<RgbaColor>,
    pub right_tag: Option<String>,
    pub right_tag_color: Option<RgbaColor>,
    pub right_text: Option<String>,
    #[dynamic(default)]
    pub pips: Vec<PickerPip>,
    pub pips_overflow: Option<String>,
    #[dynamic(default)]
    pub pips_empty_dash: bool,
    #[dynamic(default)]
    pub dimmed: bool,
    #[dynamic(default)]
    pub header: bool,
    pub detail_prefix: Option<String>,
    pub detail_prefix_color: Option<RgbaColor>,
    pub detail_tag: Option<String>,
    pub detail_text: Option<String>,
    pub detail_text_color: Option<RgbaColor>,
    pub detail_right_tag: Option<String>,
    pub detail_right_tag_color: Option<RgbaColor>,
    pub detail_right: Option<String>,
    pub footer_left: Option<Vec<PickerFooterHint>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, FromDynamic, ToDynamic)]
pub enum PickerShape {
    #[default]
    Rounded,
    Slant,
    Square,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, FromDynamic, ToDynamic)]
pub enum PickerCursorStyle {
    #[default]
    Bar,
    Block,
}

#[derive(Debug, Clone, PartialEq, FromDynamic, ToDynamic)]
pub struct PickerKeyBinding {
    pub key: DeferredKeyCode,
    #[dynamic(default)]
    pub mods: KeyModifiers,
    pub name: String,
    #[dynamic(default)]
    pub keep_open: bool,
}

#[derive(Debug, Clone, Default, PartialEq, FromDynamic, ToDynamic)]
pub struct PickerStyle {
    #[dynamic(default)]
    pub shape: PickerShape,
    pub row_shape: Option<PickerShape>,
    pub corner_size: Option<f32>,
    pub row_corner_size: Option<f32>,
    pub width: Option<f32>,
    pub max_rows: Option<usize>,

    pub title_font: Option<TextStyle>,
    pub title_font_size: Option<f64>,
    pub prompt_font: Option<TextStyle>,
    pub prompt_font_size: Option<f64>,
    pub meta_font: Option<TextStyle>,
    pub meta_font_size: Option<f64>,
    #[dynamic(default)]
    pub row_uppercase: bool,

    pub scrim_color: Option<RgbaColor>,
    pub bg_color: Option<RgbaColor>,
    pub border_color: Option<RgbaColor>,
    pub top_border_color: Option<RgbaColor>,
    pub top_border_width: Option<f32>,
    pub inset_x: Option<f32>,

    pub prompt_bg_color: Option<RgbaColor>,
    pub prompt_border_color: Option<RgbaColor>,
    pub prompt_fg_color: Option<RgbaColor>,
    pub prompt_icon: Option<String>,
    pub prompt_icon_color: Option<RgbaColor>,
    pub placeholder_color: Option<RgbaColor>,
    pub ghost_color: Option<RgbaColor>,
    pub cursor_color: Option<RgbaColor>,
    pub cursor_style: Option<PickerCursorStyle>,
    pub match_fg_color: Option<RgbaColor>,

    pub list_padding_x: Option<f32>,
    pub list_padding_y: Option<f32>,
    pub row_gap: Option<f32>,
    pub row_padding_x: Option<f32>,
    pub row_padding_y: Option<f32>,
    pub row_bg_color: Option<RgbaColor>,
    pub row_closed_bg_color: Option<RgbaColor>,
    pub row_hover_bg_color: Option<RgbaColor>,
    pub row_divider_color: Option<RgbaColor>,
    pub row_fg_color: Option<RgbaColor>,
    pub row_closed_fg_color: Option<RgbaColor>,
    pub row_meta_color: Option<RgbaColor>,

    pub selected_bg_color: Option<RgbaColor>,
    pub selected_fg_color: Option<RgbaColor>,
    pub selected_meta_color: Option<RgbaColor>,
    pub selected_detail_color: Option<RgbaColor>,
    pub selected_border_color: Option<RgbaColor>,
    pub selected_top_border_color: Option<RgbaColor>,
    pub selected_left_border_color: Option<RgbaColor>,
    pub selected_left_border_width: Option<f32>,
    pub selected_prefix: Option<String>,
    pub selected_pip_border_color: Option<RgbaColor>,
    pub selected_quiet_pip_color: Option<RgbaColor>,
    pub selected_invert_detail_accent: Option<bool>,

    pub pip_track_width: Option<f32>,
    pub pip_width: Option<f32>,
    pub pip_slanted: Option<bool>,
    pub pip_rounded: Option<bool>,
    pub pip_dash_color: Option<RgbaColor>,

    pub footer_bg_color: Option<RgbaColor>,
    pub footer_border_color: Option<RgbaColor>,
    pub footer_fg_color: Option<RgbaColor>,
    pub footer_key_color: Option<RgbaColor>,
    #[dynamic(default)]
    pub footer_bracket_keys: bool,
}

#[derive(Debug, Clone, FromDynamic, ToDynamic)]
pub struct PickerOptions {
    pub action: KeyAssignment,
    pub items: Vec<PickerItem>,
    pub placeholder: Option<String>,
    pub prompt_right: Option<String>,
    pub breadcrumb: Option<String>,
    pub breadcrumb_color: Option<RgbaColor>,
    pub initial_query: Option<String>,
    pub initial_selected_id: Option<String>,
    pub empty_text: Option<String>,
    #[dynamic(default)]
    pub keys: Vec<PickerKeyBinding>,
    #[dynamic(default)]
    pub footer_left: Vec<PickerFooterHint>,
    #[dynamic(default)]
    pub footer_right: Vec<PickerFooterHint>,
    #[dynamic(default)]
    pub style: PickerStyle,
}
impl_lua_conversion_dynamic!(PickerOptions);

#[derive(Debug, Clone, PartialEq, FromDynamic, ToDynamic)]
pub struct PickerResult {
    pub key: String,
    pub id: Option<String>,
    pub sub_id: Option<String>,
    pub label: Option<String>,
    pub query: String,
    pub index: Option<usize>,
}
impl_lua_conversion_dynamic!(PickerResult);

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", derive(serde::Serialize, serde::Deserialize))]
pub struct MatchedRow {
    pub item_idx: usize,
    pub label_indices: Vec<u32>,
    pub sub_idx: Option<usize>,
    pub sub_indices: Vec<u32>,
}

/// A display index can be reused by the next filter result. Match the
/// original item and child, even if their optional ids are identical.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", derive(serde::Serialize, serde::Deserialize))]
pub struct PickerHit {
    display_idx: usize,
    item_idx: usize,
    sub_idx: Option<usize>,
}
impl PickerHit {
    fn matches(self, rows: &[MatchedRow], top: usize, count: usize) -> bool {
        self.display_idx >= top
            && self.display_idx - top < count
            && rows
                .get(self.display_idx)
                .is_some_and(|row| row.item_idx == self.item_idx && row.sub_idx == self.sub_idx)
    }
}

struct MatchState {
    query: String,
    rows: Vec<MatchedRow>,
}

struct FontInputs {
    config: config::ConfigHandle,
    dpi: usize,
    scale: f64,
}

impl FontInputs {
    fn matches(&self, config: &config::ConfigHandle, dpi: usize, scale: f64) -> bool {
        std::ptr::eq(&*self.config, &**config) && self.dpi == dpi && self.scale == scale
    }
}

struct CachedFonts {
    inputs: FontInputs,
    title: Rc<LoadedFont>,
    prompt: Rc<LoadedFont>,
    meta: Rc<LoadedFont>,
}

pub struct PickerModal {
    pub(super) origin: Option<super::InteractionToken>,
    opts: PickerOptions,
    query: RefCell<String>,
    matches: RefCell<Option<MatchState>>,
    selected_row: RefCell<usize>,
    top_row: RefCell<usize>,
    max_rows_on_screen: RefCell<usize>,
    element: RefCell<Option<Vec<ComputedElement>>>,
    fonts: RefCell<Option<CachedFonts>>,
}

/// Sanitize clipboard text pasted into the single-line picker query:
/// take the first non-empty line and drop control characters.
pub fn sanitize_paste_text(raw: &str) -> String {
    let first_line = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    first_line
        .chars()
        .filter(|c| !c.is_control())
        .take(256)
        .collect()
}

/// Score `pat` against each non-empty line in `text` independently so letters
/// from separate aliases or checkout names never combine into false matches.
fn best_line_score(
    pat: &nucleo_matcher::pattern::Pattern,
    text: &str,
    buf: &mut Vec<char>,
    matcher: &mut nucleo_matcher::Matcher,
) -> Option<u32> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter_map(|line| pat.score(Utf32Str::new(line, buf), matcher))
        .max()
}

fn is_word_prefix_match(text: &str, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return false;
    }
    let lower = text.to_lowercase();
    if lower == query_lower || lower.starts_with(query_lower) {
        return true;
    }
    lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| !word.is_empty() && word.starts_with(query_lower))
}

/// Whether `query_lower` occurs in `text` with no letter or digit on either
/// side, so "t1" is a whole word of "t1 left" but not of "t14 left".
fn is_whole_word_match(text: &str, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return false;
    }
    let lower = text.to_lowercase();
    let is_word_char = |c: Option<char>| c.map_or(false, char::is_alphanumeric);
    lower.match_indices(query_lower).any(|(at, _)| {
        !is_word_char(lower[..at].chars().next_back())
            && !is_word_char(lower[at + query_lower.len()..].chars().next())
    })
}

/// How many of the query's words occur in `text` as whole words.
fn count_whole_words(words: &[QueryWord], text: &str) -> usize {
    words
        .iter()
        .filter(|word| !word.negative && is_whole_word_match(text, &word.lower))
        .count()
}

struct QueryWord {
    pattern: nucleo_matcher::pattern::Pattern,
    lower: String,
    negative: bool,
}

fn query_words(query: &str) -> Vec<QueryWord> {
    query
        .split_whitespace()
        .map(|word| {
            let pattern = matcher_pattern(word);
            let negative = pattern.atoms.iter().any(|atom| atom.negative);
            QueryWord {
                pattern,
                lower: word.to_lowercase(),
                negative,
            }
        })
        .collect()
}

struct SubMatch {
    tier: u8,
    whole_words: usize,
    score: u32,
    label_indices: Vec<u32>,
    sub_indices: Vec<u32>,
}

/// Match a query against an item's label and one of its sub_items together,
/// so one query can name both ("myproject build" finds the build row of
/// myproject).
///
/// Every word must match the label or the sub_item, and at least one must
/// match the sub_item: a query the label matches alone is ranked by the label.
/// A word is scored, and judged for the word-prefix tier, in the sub_item when
/// it matches there and in the label otherwise, and is highlighted in both
/// when it matches both. A negated word must hold in both. A one-word query
/// therefore matches exactly as it would against the sub_item alone.
fn match_with_sub_item(
    words: &[QueryWord],
    label: &str,
    text: &str,
    buf: &mut Vec<char>,
    matcher: &mut nucleo_matcher::Matcher,
) -> Option<SubMatch> {
    let mut m = SubMatch {
        tier: 2,
        whole_words: 0,
        score: 0,
        label_indices: vec![],
        sub_indices: vec![],
    };
    let mut matched_text = false;
    let mut hits = Vec::new();
    for word in words {
        hits.clear();
        let in_text = word
            .pattern
            .indices(Utf32Str::new(text, buf), matcher, &mut hits);
        if in_text.is_some() {
            m.sub_indices.extend_from_slice(&hits);
        }
        hits.clear();
        let in_label = word
            .pattern
            .indices(Utf32Str::new(label, buf), matcher, &mut hits);
        if in_label.is_some() {
            m.label_indices.extend_from_slice(&hits);
        }
        if word.negative {
            if in_text.is_none() || in_label.is_none() {
                return None;
            }
            continue;
        }
        let (score, scored_in) = match (in_text, in_label) {
            (Some(score), _) => {
                matched_text = true;
                (score, text)
            }
            (None, Some(score)) => (score, label),
            (None, None) => return None,
        };
        m.score += score;
        if !is_word_prefix_match(scored_in, &word.lower) {
            m.tier = 0;
        }
        if is_whole_word_match(scored_in, &word.lower) {
            m.whole_words += 1;
        }
    }
    if !matched_text {
        return None;
    }
    for indices in [&mut m.label_indices, &mut m.sub_indices] {
        indices.sort_unstable();
        indices.dedup();
    }
    Some(m)
}

/// Compute filtered and ranked rows for `query`.
///
/// Empty query preserves the caller's exact item ordering (including headers).
/// Non-empty queries drop headers and rank matches as:
/// exact label (4) > prefix label (3) > exact/word-prefix sub_item (2)
/// > fuzzy label (1) > fuzzy sub_item / `search_text` (0).
/// Within a tier, rows where more query words are whole words come first
/// ("t1" ranks "t1" above "t14"), then the matcher's score decides.
/// A sub_item match may take some of the query's words from the label
/// (`match_with_sub_item`).
/// A query containing `/` splits into `label_query/scope_query`, requiring
/// the left part to match `label` (when non-empty) and the right part to match
/// `scope_text` per-line (falling back to `label` / `search_text` when
/// `scope_text` is unset). `scope_text` never matches queries without `/`.
pub fn compute_matches(query: &str, items: &[PickerItem]) -> Vec<MatchedRow> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return items
            .iter()
            .enumerate()
            .map(|(item_idx, _)| MatchedRow {
                item_idx,
                label_indices: vec![],
                sub_idx: None,
                sub_indices: vec![],
            })
            .collect();
    }

    let (label_q, scope_q) = match trimmed.split_once('/') {
        Some((l, r)) => (l.trim(), Some(r.trim())),
        None => (trimmed, None),
    };

    let label_pat = (!label_q.is_empty()).then(|| matcher_pattern(label_q));
    let scope_pat = scope_q.filter(|s| !s.is_empty()).map(matcher_pattern);
    let label_q_lower = label_q.to_lowercase();
    let words = query_words(label_q);

    struct Scored {
        tier: u8,
        whole_words: usize,
        score: u32,
        item_idx: usize,
        label_indices: Vec<u32>,
        sub_idx: Option<usize>,
        sub_indices: Vec<u32>,
    }

    let mut scored: Vec<Scored> = Vec::new();
    MATCHER.with_borrow_mut(|matcher| {
        let mut buf = Vec::new();
        for (item_idx, item) in items.iter().enumerate() {
            if item.header {
                continue;
            }
            let mut label_indices: Vec<u32> = Vec::new();

            if let Some(scope_pat) = &scope_pat {
                let matched_scope = match &item.scope_text {
                    Some(scope) => best_line_score(scope_pat, scope, &mut buf, matcher).is_some(),
                    None => {
                        scope_pat
                            .score(Utf32Str::new(&item.label, &mut buf), matcher)
                            .is_some()
                            || item
                                .search_text
                                .as_deref()
                                .and_then(|extra| {
                                    best_line_score(scope_pat, extra, &mut buf, matcher)
                                })
                                .is_some()
                    }
                };
                if !matched_scope {
                    continue;
                }
            }

            if let Some(pat) = &label_pat {
                let label_lower = item.label.to_lowercase();
                let label_match = pat
                    .indices(
                        Utf32Str::new(&item.label, &mut buf),
                        matcher,
                        &mut label_indices,
                    )
                    .map(|score| {
                        label_indices.sort_unstable();
                        label_indices.dedup();
                        let tier = if label_lower == label_q_lower {
                            4
                        } else if label_lower.starts_with(&label_q_lower) {
                            3
                        } else {
                            1
                        };
                        (tier, score)
                    });

                let mut best_sub: Option<(usize, SubMatch)> = None;
                if scope_q.is_none() {
                    for (si, sub) in item.sub_items.iter().enumerate() {
                        if sub.text.is_empty() {
                            continue;
                        }
                        let Some(m) =
                            match_with_sub_item(&words, &item.label, &sub.text, &mut buf, matcher)
                        else {
                            continue;
                        };
                        let replace = match &best_sub {
                            None => true,
                            Some((_, b)) => {
                                (m.tier, m.whole_words, m.score) > (b.tier, b.whole_words, b.score)
                            }
                        };
                        if replace {
                            best_sub = Some((si, m));
                        }
                    }
                }

                let label_row = label_match.map(|(tier, score)| Scored {
                    tier,
                    whole_words: count_whole_words(&words, &item.label),
                    score,
                    item_idx,
                    label_indices,
                    sub_idx: None,
                    sub_indices: vec![],
                });
                let sub_row = best_sub.map(|(si, m)| Scored {
                    tier: m.tier,
                    whole_words: m.whole_words,
                    score: m.score,
                    item_idx,
                    label_indices: m.label_indices,
                    sub_idx: Some(si),
                    sub_indices: m.sub_indices,
                });
                let row = match (label_row, sub_row) {
                    (Some(l), _) if l.tier >= 3 => Some(l),
                    (_, Some(s)) if s.tier >= 2 => Some(s),
                    (l, s) => l.or(s),
                };
                let row = row.or_else(|| {
                    let extra = item.search_text.as_deref().filter(|_| scope_q.is_none())?;
                    let score = best_line_score(pat, extra, &mut buf, matcher)?;
                    Some(Scored {
                        tier: 0,
                        whole_words: count_whole_words(&words, extra),
                        score,
                        item_idx,
                        label_indices: vec![],
                        sub_idx: None,
                        sub_indices: vec![],
                    })
                });
                scored.extend(row);
            } else {
                // Leading slash like "/s2": scope matched above.
                scored.push(Scored {
                    tier: 1,
                    whole_words: 0,
                    score: 0,
                    item_idx,
                    label_indices: vec![],
                    sub_idx: None,
                    sub_indices: vec![],
                });
            }
        }
    });

    // Preserve input order on ties (so open / MRU projects stay above closed ones).
    scored.sort_by(|a, b| {
        b.tier
            .cmp(&a.tier)
            .then_with(|| b.whole_words.cmp(&a.whole_words))
            .then_with(|| b.score.cmp(&a.score))
            .then_with(|| a.item_idx.cmp(&b.item_idx))
    });

    scored
        .into_iter()
        .map(|s| MatchedRow {
            item_idx: s.item_idx,
            label_indices: s.label_indices,
            sub_idx: s.sub_idx,
            sub_indices: s.sub_indices,
        })
        .collect()
}

/// If `query` is a non-empty strict case-insensitive prefix of the top matched
/// item's label (and contains no `/` scope suffix), returns the remaining
/// suffix for inline ghost autocomplete and `Tab` completion.
pub fn ghost_completion<'a>(
    query: &str,
    rows: &[MatchedRow],
    items: &'a [PickerItem],
) -> Option<&'a str> {
    if query.is_empty() || query.contains('/') {
        return None;
    }
    let first = rows.iter().find(|r| !items[r.item_idx].header)?;
    if first.sub_idx.is_some() {
        return None;
    }
    let label = items[first.item_idx].label.as_str();
    let q_chars: Vec<char> = query.chars().collect();
    let l_chars: Vec<char> = label.chars().collect();
    if q_chars.len() >= l_chars.len() {
        return None;
    }
    for (qc, lc) in q_chars.iter().zip(l_chars.iter()) {
        if qc.to_lowercase().ne(lc.to_lowercase()) {
            return None;
        }
    }
    let byte_offset = label
        .char_indices()
        .nth(q_chars.len())
        .map(|(idx, _)| idx)?;
    Some(&label[byte_offset..])
}

/// Find the first selectable (non-header) row index in `rows`, or 0 if empty.
fn first_selectable(rows: &[MatchedRow], items: &[PickerItem]) -> usize {
    rows.iter()
        .position(|r| !items[r.item_idx].header)
        .unwrap_or(0)
}

/// Move `current` by `delta` rows while skipping unselectable headers.
pub fn move_selection_skipping_headers(
    current: usize,
    delta: isize,
    rows: &[MatchedRow],
    items: &[PickerItem],
) -> usize {
    if rows.is_empty() || delta == 0 {
        return current.min(rows.len().saturating_sub(1));
    }
    let step: isize = if delta > 0 { 1 } else { -1 };
    let mut remaining = delta.unsigned_abs();
    let mut pos = current.min(rows.len() - 1);
    let mut last_valid = if !items[rows[pos].item_idx].header {
        pos
    } else {
        first_selectable(rows, items)
    };
    while remaining > 0 {
        let next = pos as isize + step;
        if next < 0 || next >= rows.len() as isize {
            break;
        }
        pos = next as usize;
        if !items[rows[pos].item_idx].header {
            last_valid = pos;
            remaining -= 1;
        }
    }
    last_valid
}

fn normalize_term_key(key: KeyCode, mut mods: KeyModifiers) -> (KeyCode, KeyModifiers) {
    if mods.intersects(KeyModifiers::LEFT_ALT | KeyModifiers::RIGHT_ALT) {
        mods |= KeyModifiers::ALT;
    }
    if mods.intersects(KeyModifiers::LEFT_CTRL | KeyModifiers::RIGHT_CTRL) {
        mods |= KeyModifiers::CTRL;
    }
    if mods.intersects(KeyModifiers::LEFT_SHIFT | KeyModifiers::RIGHT_SHIFT) {
        mods |= KeyModifiers::SHIFT;
    }
    let mods = mods.remove_positional_mods();
    match key {
        KeyCode::Char(c) if c.is_ascii_alphabetic() => {
            if mods.contains(KeyModifiers::SHIFT) || c.is_ascii_uppercase() {
                (
                    KeyCode::Char(c.to_ascii_uppercase()),
                    mods | KeyModifiers::SHIFT,
                )
            } else {
                (KeyCode::Char(c.to_ascii_lowercase()), mods)
            }
        }
        other => (other, mods),
    }
}

fn deferred_to_term_key(dk: &DeferredKeyCode) -> Option<KeyCode> {
    use window::KeyCode as WK;
    match dk.resolve(KeyMapPreference::Mapped) {
        WK::Char('\r') => Some(KeyCode::Enter),
        WK::Char('\t') => Some(KeyCode::Tab),
        WK::Char('\u{1b}') => Some(KeyCode::Escape),
        WK::Char('\u{08}') => Some(KeyCode::Backspace),
        WK::Char('\u{7f}') => Some(KeyCode::Delete),
        WK::Char(c) => Some(KeyCode::Char(c)),
        WK::LeftArrow => Some(KeyCode::LeftArrow),
        WK::RightArrow => Some(KeyCode::RightArrow),
        WK::UpArrow => Some(KeyCode::UpArrow),
        WK::DownArrow => Some(KeyCode::DownArrow),
        WK::Home => Some(KeyCode::Home),
        WK::End => Some(KeyCode::End),
        WK::PageUp => Some(KeyCode::PageUp),
        WK::PageDown => Some(KeyCode::PageDown),
        WK::Insert => Some(KeyCode::Insert),
        WK::Function(n) => Some(KeyCode::Function(n)),
        _ => None,
    }
}

/// Check if `(key, mods)` matches a configured `PickerKeyBinding`.
pub fn match_key_binding<'a>(
    bindings: &'a [PickerKeyBinding],
    key: KeyCode,
    mods: KeyModifiers,
) -> Option<&'a PickerKeyBinding> {
    let (norm_key, norm_mods) = normalize_term_key(key, mods);
    bindings.iter().find(|b| {
        let Some(b_key) = deferred_to_term_key(&b.key) else {
            return false;
        };
        let (bn_key, bn_mods) = normalize_term_key(b_key, b.mods);
        bn_key == norm_key && bn_mods == norm_mods
    })
}

pub(super) fn truncate_with_ellipsis(text: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    let width = termwiz::cell::unicode_column_width(text, None);
    if width <= max_cols {
        return text.to_string();
    }
    if max_cols == 1 {
        return "…".to_string();
    }
    let mut out = truncate_right(text, max_cols - 1);
    out.push('…');
    out
}

pub(super) fn delete_last_word(s: &mut String) {
    while s.ends_with(char::is_whitespace) {
        s.pop();
    }
    while let Some(c) = s.chars().last() {
        if c.is_whitespace() || c == '/' || c == '-' {
            s.pop();
            break;
        }
        s.pop();
    }
}

pub(super) fn rgba_or(opt: Option<RgbaColor>, fallback: LinearRgba) -> LinearRgba {
    opt.map(|c| c.to_linear()).unwrap_or(fallback)
}

fn corners_for_shape(
    shape: PickerShape,
    radius: f32,
    height: f32,
    full_height_slant: bool,
) -> Option<Corners> {
    match shape {
        PickerShape::Square => None,
        PickerShape::Rounded => {
            let r = radius.min(height / 2.0).max(0.0);
            if r <= 0.5 {
                return None;
            }
            let round = |poly| SizedPoly {
                width: Dimension::Pixels(r),
                height: Dimension::Pixels(r),
                poly,
            };
            Some(Corners {
                top_left: round(TOP_LEFT_ROUNDED_CORNER),
                top_right: round(TOP_RIGHT_ROUNDED_CORNER),
                bottom_left: round(BOTTOM_LEFT_ROUNDED_CORNER),
                bottom_right: round(BOTTOM_RIGHT_ROUNDED_CORNER),
            })
        }
        PickerShape::Slant => {
            let run = radius.min(height).max(0.0);
            if run <= 0.5 {
                return None;
            }
            let h = if full_height_slant { height } else { run };
            let cut = |poly| SizedPoly {
                width: Dimension::Pixels(run),
                height: Dimension::Pixels(h),
                poly,
            };
            let uncut = if full_height_slant {
                SizedPoly {
                    width: Dimension::Pixels(run),
                    height: Dimension::Pixels(0.0),
                    poly: &[],
                }
            } else {
                SizedPoly::none()
            };
            Some(Corners {
                top_left: cut(SLANT_TOP_LEFT),
                top_right: uncut,
                bottom_left: uncut,
                bottom_right: cut(SLANT_BOTTOM_RIGHT),
            })
        }
    }
}

#[cfg(target_os = "macos")]
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) struct PickerView {
    style_and_items: super::scene::Setting,
    query: String,
    rows: Vec<MatchedRow>,
    selected: usize,
    top: usize,
}

#[cfg(target_os = "macos")]
impl PickerModal {
    pub(super) fn presentation(&self) -> PickerView {
        self.ensure_matches();
        let mut opts = self.opts.clone();
        opts.action = KeyAssignment::Nop;
        opts.keys.clear();
        opts.initial_selected_id = None;
        opts.initial_query = None;
        for item in &mut opts.items {
            item.id = None;
            item.search_text = None;
            item.scope_text = None;
            for sub_item in &mut item.sub_items {
                sub_item.id = None;
            }
        }
        let matches = self.matches.borrow();
        let matches = matches.as_ref().expect("matches prepared above");
        PickerView {
            style_and_items: opts.to_dynamic().into(),
            query: matches.query.clone(),
            rows: matches.rows.clone(),
            selected: *self.selected_row.borrow(),
            top: *self.top_row.borrow(),
        }
    }

    pub(super) fn measurements(&self) -> (usize, usize) {
        (*self.max_rows_on_screen.borrow(), *self.top_row.borrow())
    }

    pub(super) fn set_measurements(&self, visible: usize, top: usize) {
        *self.max_rows_on_screen.borrow_mut() = visible;
        *self.top_row.borrow_mut() = top;
    }
}

#[cfg(target_os = "macos")]
impl PickerView {
    pub(super) fn check_measurements(&self, visible: usize, top: usize) -> bool {
        visible > 0
            && top <= self.selected
            && self.selected - top < visible
            && self.selected < self.rows.len().max(1)
    }

    pub(super) fn install(&self, term: &TermWindow, same_panel: bool) -> anyhow::Result<()> {
        let current = term.get_modal();
        if let Some(live) = current
            .as_ref()
            .filter(|_| same_panel)
            .and_then(|m| m.downcast_ref::<PickerModal>())
        {
            let changed = *live.query.borrow() != self.query
                || *live.selected_row.borrow() != self.selected
                || *live.top_row.borrow() != self.top
                || live
                    .matches
                    .borrow()
                    .as_ref()
                    .is_none_or(|m| m.rows != self.rows);
            if changed {
                live.element.borrow_mut().take();
                *live.query.borrow_mut() = self.query.clone();
                *live.selected_row.borrow_mut() = self.selected;
                *live.top_row.borrow_mut() = self.top;
                live.matches.borrow_mut().replace(MatchState {
                    query: self.query.clone(),
                    rows: self.rows.clone(),
                });
            }
            return Ok(());
        }
        let opts: PickerOptions = super::scene::resolve_display(&self.style_and_items)?;
        anyhow::ensure!(
            matches!(opts.action, KeyAssignment::Nop) && opts.keys.is_empty(),
            "unexpected picker actions"
        );
        anyhow::ensure!(
            self.selected < self.rows.len().max(1)
                && self.top <= self.selected
                && self.rows.len() <= opts.items.len(),
            "invalid picker scroll position"
        );
        for row in &self.rows {
            anyhow::ensure!(
                opts.items
                    .get(row.item_idx)
                    .is_some_and(|item| row.sub_idx.is_none_or(|n| n < item.sub_items.len())),
                "invalid picker choice"
            );
        }
        let max_rows = opts.style.max_rows.unwrap_or(8).max(1);
        term.set_modal(Rc::new(PickerModal {
            origin: None,
            opts,
            query: RefCell::new(self.query.clone()),
            matches: RefCell::new(Some(MatchState {
                query: self.query.clone(),
                rows: self.rows.clone(),
            })),
            selected_row: RefCell::new(self.selected),
            top_row: RefCell::new(self.top),
            max_rows_on_screen: RefCell::new(max_rows),
            element: RefCell::new(None),
            fonts: RefCell::new(None),
        }));
        Ok(())
    }
}

impl PickerModal {
    pub fn new(opts: PickerOptions) -> anyhow::Result<Self> {
        match &opts.action {
            KeyAssignment::EmitEvent(_) => (),
            _ => {
                anyhow::bail!(
                    "show_picker requires action to be defined by wezterm.action_callback"
                )
            }
        };
        let initial_query = opts.initial_query.clone().unwrap_or_default();
        let initial_rows = compute_matches(&initial_query, &opts.items);
        let initial_sel = opts
            .initial_selected_id
            .as_deref()
            .and_then(|target_id| {
                initial_rows
                    .iter()
                    .position(|r| opts.items[r.item_idx].id.as_deref() == Some(target_id))
            })
            .unwrap_or_else(|| first_selectable(&initial_rows, &opts.items));

        let max_rows = opts.style.max_rows.unwrap_or(8).max(1);
        let top_row = if initial_sel >= max_rows {
            initial_sel + 1 - max_rows
        } else {
            0
        };

        Ok(Self {
            origin: None,
            opts,
            query: RefCell::new(initial_query.clone()),
            matches: RefCell::new(Some(MatchState {
                query: initial_query,
                rows: initial_rows,
            })),
            selected_row: RefCell::new(initial_sel),
            top_row: RefCell::new(top_row),
            max_rows_on_screen: RefCell::new(max_rows),
            element: RefCell::new(None),
            fonts: RefCell::new(None),
        })
    }

    fn resolve_fonts(&self, term_window: &TermWindow) -> anyhow::Result<()> {
        if self.fonts.borrow().is_some() {
            return Ok(());
        }
        let style = &self.opts.style;
        let title = match (&style.title_font, style.title_font_size) {
            (Some(ts), Some(sz)) => term_window.fonts.load_font_with_size(ts, sz)?,
            (Some(ts), None) => term_window.fonts.load_font_with_size(ts, 13.5)?,
            (None, Some(sz)) => {
                let fallback = term_window
                    .config
                    .window_frame
                    .font
                    .clone()
                    .unwrap_or_else(|| term_window.config.font.clone());
                term_window.fonts.load_font_with_size(&fallback, sz)?
            }
            (None, None) => term_window.fonts.title_font()?,
        };
        let mono_base = term_window.config.font.clone();
        let prompt = term_window.fonts.load_font_with_size(
            style.prompt_font.as_ref().unwrap_or(&mono_base),
            style.prompt_font_size.unwrap_or(13.5),
        )?;
        let meta = term_window.fonts.load_font_with_size(
            style.meta_font.as_ref().unwrap_or(&mono_base),
            style.meta_font_size.unwrap_or(10.5),
        )?;
        self.fonts.borrow_mut().replace(CachedFonts {
            inputs: FontInputs {
                config: term_window.config.clone(),
                dpi: term_window.fonts.get_dpi(),
                scale: term_window.fonts.get_font_scale(),
            },
            title,
            prompt,
            meta,
        });
        Ok(())
    }

    fn ensure_matches(&self) {
        let query = self.query.borrow();
        let needs_rebuild = self
            .matches
            .borrow()
            .as_ref()
            .map(|m| m.query != *query)
            .unwrap_or(true);
        if needs_rebuild {
            let rows = compute_matches(&query, &self.opts.items);
            let sel = first_selectable(&rows, &self.opts.items);
            *self.selected_row.borrow_mut() = sel;
            *self.top_row.borrow_mut() = 0;
            self.matches.borrow_mut().replace(MatchState {
                query: query.clone(),
                rows,
            });
        }
    }

    fn clamp_scroll(&self) {
        let max_rows = (*self.max_rows_on_screen.borrow()).max(1);
        let sel = *self.selected_row.borrow();
        let mut top = self.top_row.borrow_mut();
        if sel < *top {
            *top = sel;
        } else if sel >= *top + max_rows {
            *top = sel + 1 - max_rows;
        }
    }

    fn move_by(&self, delta: isize) {
        self.ensure_matches();
        let matches = self.matches.borrow();
        let rows = &matches.as_ref().unwrap().rows;
        let current = *self.selected_row.borrow();
        let next = move_selection_skipping_headers(current, delta, rows, &self.opts.items);
        *self.selected_row.borrow_mut() = next;
        drop(matches);
        self.clamp_scroll();
    }

    pub fn scroll_by(&self, delta: isize, term_window: &mut TermWindow) {
        self.move_by(delta);
        term_window.invalidate_modal();
    }

    pub fn activate_display_row(&self, hit: PickerHit, term_window: &mut TermWindow) {
        self.ensure_matches();
        {
            let matches = self.matches.borrow();
            let rows = &matches.as_ref().unwrap().rows;
            let top = *self.top_row.borrow();
            let count = *self.max_rows_on_screen.borrow();
            if !hit.matches(rows, top, count) || self.opts.items[hit.item_idx].header {
                return;
            }
        }
        *self.selected_row.borrow_mut() = hit.display_idx;
        self.clamp_scroll();
        self.fire_action("enter", false, term_window);
    }

    pub fn paste_text(&self, raw: &str, term_window: &mut TermWindow) {
        let clean = sanitize_paste_text(raw);
        if clean.is_empty() {
            return;
        }
        self.query.borrow_mut().push_str(&clean);
        self.ensure_matches();
        term_window.invalidate_modal();
    }

    fn fire_action(&self, key_name: &str, keep_open: bool, term_window: &mut TermWindow) {
        self.ensure_matches();
        let query = self.query.borrow().clone();
        let result = {
            let matches = self.matches.borrow();
            let rows = &matches.as_ref().unwrap().rows;
            let sel = *self.selected_row.borrow();
            match rows
                .get(sel)
                .filter(|r| !self.opts.items[r.item_idx].header)
            {
                Some(r) => {
                    let item = &self.opts.items[r.item_idx];
                    let sub_id = r
                        .sub_idx
                        .and_then(|si| item.sub_items.get(si))
                        .and_then(|s| s.id.clone());
                    PickerResult {
                        key: key_name.to_string(),
                        id: item.id.clone(),
                        sub_id,
                        label: Some(item.label.clone()),
                        query,
                        index: Some(r.item_idx + 1),
                    }
                }
                None => PickerResult {
                    key: key_name.to_string(),
                    id: None,
                    sub_id: None,
                    label: None,
                    query,
                    index: None,
                },
            }
        };

        if let Some(origin) = &self.origin {
            origin.dispatch_panel(term_window, self, &self.opts.action, keep_open, result);
        }
    }

    pub(super) fn compute_rect_element(
        term_window: &TermWindow,
        font: &Rc<LoadedFont>,
        metrics: &RenderMetrics,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        zindex: i8,
        colors: ElementColors,
        hover_colors: Option<ElementColors>,
        border: BoxDimension,
        corners: Option<Corners>,
        item_type: Option<UIItemType>,
    ) -> anyhow::Result<ComputedElement> {
        let dims = term_window.dimensions;
        let mut el = Element::new(font, ElementContent::Children(vec![]))
            .colors(colors)
            .hover_colors(hover_colors)
            .border(border)
            .border_corners(corners)
            .min_width(Some(Dimension::Pixels(
                (w - border.left.evaluate_as_pixels(DimensionContext {
                    dpi: dims.dpi as f32,
                    pixel_max: dims.pixel_width as f32,
                    pixel_cell: metrics.cell_size.width as f32,
                }) - border.right.evaluate_as_pixels(DimensionContext {
                    dpi: dims.dpi as f32,
                    pixel_max: dims.pixel_width as f32,
                    pixel_cell: metrics.cell_size.width as f32,
                }))
                .max(0.0),
            )))
            .min_height(Some(Dimension::Pixels(
                (h - border.top.evaluate_as_pixels(DimensionContext {
                    dpi: dims.dpi as f32,
                    pixel_max: dims.pixel_height as f32,
                    pixel_cell: metrics.cell_size.height as f32,
                }) - border.bottom.evaluate_as_pixels(DimensionContext {
                    dpi: dims.dpi as f32,
                    pixel_max: dims.pixel_height as f32,
                    pixel_cell: metrics.cell_size.height as f32,
                }))
                .max(0.0),
            )));
        if let Some(it) = item_type {
            el = el.item_type(it);
        }
        let ctx = LayoutContext {
            width: DimensionContext {
                dpi: dims.dpi as f32,
                pixel_max: dims.pixel_width as f32,
                pixel_cell: metrics.cell_size.width as f32,
            },
            height: DimensionContext {
                dpi: dims.dpi as f32,
                pixel_max: dims.pixel_height as f32,
                pixel_cell: metrics.cell_size.height as f32,
            },
            bounds: euclid::rect(x, y, w.max(0.0), h.max(0.0)),
            metrics,
            gl_state: term_window.render_state.as_ref().unwrap(),
            zindex,
        };
        term_window.compute_element(&ctx, &el)
    }

    pub(super) fn compute_text_element(
        term_window: &TermWindow,
        font: &Rc<LoadedFont>,
        metrics: &RenderMetrics,
        x: f32,
        y: f32,
        max_w: f32,
        zindex: i8,
        text: String,
        fg: LinearRgba,
    ) -> anyhow::Result<ComputedElement> {
        let dims = term_window.dimensions;
        let el = Element::new(font, ElementContent::Text(text)).colors(ElementColors {
            border: BorderColor::default(),
            bg: LinearRgba::TRANSPARENT.into(),
            text: fg.into(),
        });
        let ctx = LayoutContext {
            width: DimensionContext {
                dpi: dims.dpi as f32,
                pixel_max: dims.pixel_width as f32,
                pixel_cell: metrics.cell_size.width as f32,
            },
            height: DimensionContext {
                dpi: dims.dpi as f32,
                pixel_max: dims.pixel_height as f32,
                pixel_cell: metrics.cell_size.height as f32,
            },
            bounds: euclid::rect(x, y, max_w.max(1.0), metrics.cell_size.height as f32 + 4.0),
            metrics,
            gl_state: term_window.render_state.as_ref().unwrap(),
            zindex,
        };
        term_window.compute_element(&ctx, &el)
    }

    /// Append text runs for `text` at `(x, y)` within `max_w`, coloring characters
    /// whose 0-based char indices appear in `indices` with `hi_fg` and the rest
    /// with `base_fg`. Returns the resulting x cursor after the last run.
    fn push_highlighted_runs(
        inner_elems: &mut Vec<ComputedElement>,
        term_window: &TermWindow,
        font: &Rc<LoadedFont>,
        metrics: &RenderMetrics,
        x: f32,
        y: f32,
        max_w: f32,
        zindex: i8,
        text: &str,
        truncated: bool,
        indices: &[u32],
        base_fg: LinearRgba,
        hi_fg: LinearRgba,
    ) -> anyhow::Result<f32> {
        let mut cur_x = x;
        if indices.is_empty() {
            let el = Self::compute_text_element(
                term_window,
                font,
                metrics,
                cur_x,
                y,
                max_w,
                zindex,
                text.to_string(),
                base_fg,
            )?;
            cur_x += el.bounds.width();
            inner_elems.push(el);
            return Ok(cur_x);
        }

        let char_count = text.chars().count();
        let mut run = String::new();
        let mut run_hi = false;
        for (ci, ch) in text.chars().enumerate() {
            let is_ellipsis = truncated && ci + 1 == char_count;
            let hi = !is_ellipsis && indices.binary_search(&(ci as u32)).is_ok();
            if !run.is_empty() && hi != run_hi {
                let el = Self::compute_text_element(
                    term_window,
                    font,
                    metrics,
                    cur_x,
                    y,
                    (max_w - (cur_x - x)).max(1.0),
                    zindex,
                    std::mem::take(&mut run),
                    if run_hi { hi_fg } else { base_fg },
                )?;
                cur_x += el.bounds.width();
                inner_elems.push(el);
            }
            run_hi = hi;
            run.push(ch);
        }
        if !run.is_empty() {
            let el = Self::compute_text_element(
                term_window,
                font,
                metrics,
                cur_x,
                y,
                (max_w - (cur_x - x)).max(1.0),
                zindex,
                run,
                if run_hi { hi_fg } else { base_fg },
            )?;
            cur_x += el.bounds.width();
            inner_elems.push(el);
        }
        Ok(cur_x)
    }

    pub(super) fn compute_poly_element(
        term_window: &TermWindow,
        font: &Rc<LoadedFont>,
        metrics: &RenderMetrics,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        zindex: i8,
        poly: &'static [Poly],
        line_width: isize,
        color: LinearRgba,
    ) -> anyhow::Result<ComputedElement> {
        let dims = term_window.dimensions;
        let el = Element::new(
            font,
            ElementContent::Poly {
                line_width,
                poly: SizedPoly {
                    width: Dimension::Pixels(w.max(1.0)),
                    height: Dimension::Pixels(h.max(1.0)),
                    poly,
                },
            },
        )
        .colors(ElementColors {
            border: BorderColor::default(),
            bg: LinearRgba::TRANSPARENT.into(),
            text: color.into(),
        });
        let ctx = LayoutContext {
            width: DimensionContext {
                dpi: dims.dpi as f32,
                pixel_max: dims.pixel_width as f32,
                pixel_cell: metrics.cell_size.width as f32,
            },
            height: DimensionContext {
                dpi: dims.dpi as f32,
                pixel_max: dims.pixel_height as f32,
                pixel_cell: metrics.cell_size.height as f32,
            },
            bounds: euclid::rect(x, y, w.max(1.0), h.max(1.0)),
            metrics,
            gl_state: term_window.render_state.as_ref().unwrap(),
            zindex,
        };
        term_window.compute_element(&ctx, &el)
    }

    /// Push a filled panel (with optional crisp border for Rounded / Slant / Square shapes).
    pub(super) fn push_panel(
        out: &mut Vec<ComputedElement>,
        term_window: &TermWindow,
        font: &Rc<LoadedFont>,
        metrics: &RenderMetrics,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        zindex: i8,
        shape: PickerShape,
        corner_r: f32,
        full_height_slant: bool,
        bg: LinearRgba,
        hover_bg: Option<LinearRgba>,
        border_w: f32,
        border_color: Option<LinearRgba>,
        top_border_w: f32,
        top_border_color: Option<LinearRgba>,
        left_border_w: f32,
        left_border_color: Option<LinearRgba>,
        bottom_divider_w: f32,
        bottom_divider_color: Option<LinearRgba>,
        item_type: Option<UIItemType>,
    ) -> anyhow::Result<()> {
        match shape {
            PickerShape::Square => {
                let b_left = if left_border_w > 0.0 {
                    left_border_w
                } else if border_color.is_some() {
                    border_w
                } else {
                    0.0
                };
                let b_right = if border_color.is_some() {
                    border_w
                } else {
                    0.0
                };
                let b_top = if top_border_w > 0.0 {
                    top_border_w
                } else if border_color.is_some() {
                    border_w
                } else {
                    0.0
                };
                let b_bottom = if bottom_divider_w > 0.0 {
                    bottom_divider_w
                } else if border_color.is_some() {
                    border_w
                } else {
                    0.0
                };
                let bc = BorderColor {
                    left: left_border_color
                        .or(border_color)
                        .unwrap_or(LinearRgba::TRANSPARENT),
                    right: border_color.unwrap_or(LinearRgba::TRANSPARENT),
                    top: top_border_color
                        .or(border_color)
                        .unwrap_or(LinearRgba::TRANSPARENT),
                    bottom: bottom_divider_color
                        .or(border_color)
                        .unwrap_or(LinearRgba::TRANSPARENT),
                };
                let hover = hover_bg.map(|hbg| ElementColors {
                    border: bc,
                    bg: hbg.into(),
                    text: LinearRgba::TRANSPARENT.into(),
                });
                // Note: box_model draws right border using border.left width when border.right > 0.
                // When left accent border differs from right border, draw the left accent as a dedicated rect.
                if left_border_w > 0.0 && b_right > 0.0 && (left_border_w - b_right).abs() > 0.1 {
                    let base_bc = BorderColor {
                        left: border_color.unwrap_or(LinearRgba::TRANSPARENT),
                        right: border_color.unwrap_or(LinearRgba::TRANSPARENT),
                        top: bc.top,
                        bottom: bc.bottom,
                    };
                    let base_hover = hover_bg.map(|hbg| ElementColors {
                        border: base_bc,
                        bg: hbg.into(),
                        text: LinearRgba::TRANSPARENT.into(),
                    });
                    out.push(Self::compute_rect_element(
                        term_window,
                        font,
                        metrics,
                        x,
                        y,
                        w,
                        h,
                        zindex,
                        ElementColors {
                            border: base_bc,
                            bg: bg.into(),
                            text: LinearRgba::TRANSPARENT.into(),
                        },
                        base_hover,
                        BoxDimension {
                            left: Dimension::Pixels(b_right),
                            right: Dimension::Pixels(b_right),
                            top: Dimension::Pixels(b_top),
                            bottom: Dimension::Pixels(b_bottom),
                        },
                        None,
                        item_type,
                    )?);
                    if let Some(lc) = left_border_color {
                        out.push(Self::compute_poly_element(
                            term_window,
                            font,
                            metrics,
                            x,
                            y,
                            left_border_w,
                            h,
                            zindex,
                            SOLID_RECT_POLY,
                            1,
                            lc,
                        )?);
                    }
                } else {
                    out.push(Self::compute_rect_element(
                        term_window,
                        font,
                        metrics,
                        x,
                        y,
                        w,
                        h,
                        zindex,
                        ElementColors {
                            border: bc,
                            bg: bg.into(),
                            text: LinearRgba::TRANSPARENT.into(),
                        },
                        hover,
                        BoxDimension {
                            left: Dimension::Pixels(b_left),
                            right: Dimension::Pixels(b_right),
                            top: Dimension::Pixels(b_top),
                            bottom: Dimension::Pixels(b_bottom),
                        },
                        None,
                        item_type,
                    )?);
                }
            }
            PickerShape::Rounded | PickerShape::Slant => {
                // For rounded and slanted panels, box_model paints corner polygons using
                // `colors.border.top/bottom`. Nest an outer border-colored shell behind
                // an inset fill-colored inner shell so corners stay anti-aliased and exact.
                if let Some(bcol) = border_color.filter(|_| border_w > 0.0) {
                    let outer_corners = corners_for_shape(shape, corner_r, h, full_height_slant);
                    out.push(Self::compute_rect_element(
                        term_window,
                        font,
                        metrics,
                        x,
                        y,
                        w,
                        h,
                        zindex,
                        ElementColors {
                            border: BorderColor::new(bcol),
                            bg: bcol.into(),
                            text: LinearRgba::TRANSPARENT.into(),
                        },
                        None,
                        BoxDimension::default(),
                        outer_corners,
                        item_type.clone(),
                    )?);

                    let iw = (w - 2.0 * border_w).max(0.0);
                    let ih = (h - 2.0 * border_w).max(0.0);
                    let ir = (corner_r - border_w).max(0.0);
                    let inner_corners = corners_for_shape(shape, ir, ih, full_height_slant);
                    let hover = hover_bg.map(|hbg| ElementColors {
                        border: BorderColor::new(hbg),
                        bg: hbg.into(),
                        text: LinearRgba::TRANSPARENT.into(),
                    });
                    out.push(Self::compute_rect_element(
                        term_window,
                        font,
                        metrics,
                        x + border_w,
                        y + border_w,
                        iw,
                        ih,
                        zindex,
                        ElementColors {
                            border: BorderColor::new(bg),
                            bg: bg.into(),
                            text: LinearRgba::TRANSPARENT.into(),
                        },
                        hover,
                        BoxDimension::default(),
                        inner_corners,
                        None,
                    )?);

                    if shape == PickerShape::Rounded {
                        if let Some(tcol) = top_border_color {
                            let sheen_x = x + corner_r;
                            let sheen_w = (w - 2.0 * corner_r).max(0.0);
                            if sheen_w > 2.0 {
                                out.push(Self::compute_poly_element(
                                    term_window,
                                    font,
                                    metrics,
                                    sheen_x,
                                    y,
                                    sheen_w,
                                    border_w,
                                    zindex,
                                    SOLID_RECT_POLY,
                                    1,
                                    tcol,
                                )?);
                            }
                        }
                    }
                } else {
                    let corners = corners_for_shape(shape, corner_r, h, full_height_slant);
                    let hover = hover_bg.map(|hbg| ElementColors {
                        border: BorderColor::new(hbg),
                        bg: hbg.into(),
                        text: LinearRgba::TRANSPARENT.into(),
                    });
                    out.push(Self::compute_rect_element(
                        term_window,
                        font,
                        metrics,
                        x,
                        y,
                        w,
                        h,
                        zindex,
                        ElementColors {
                            border: BorderColor::new(bg),
                            bg: bg.into(),
                            text: LinearRgba::TRANSPARENT.into(),
                        },
                        hover,
                        BoxDimension::default(),
                        corners,
                        item_type,
                    )?);
                }
            }
        }
        Ok(())
    }

    fn compute(&self, term_window: &mut TermWindow) -> anyhow::Result<Vec<ComputedElement>> {
        self.resolve_fonts(term_window)?;
        let fonts_borrow = self.fonts.borrow();
        let fonts = fonts_borrow.as_ref().unwrap();

        let title_metrics = RenderMetrics::with_font_metrics(&fonts.title.metrics());
        let prompt_metrics = RenderMetrics::with_font_metrics(&fonts.prompt.metrics());
        let meta_metrics = RenderMetrics::with_font_metrics(&fonts.meta.metrics());

        let dims = term_window.dimensions;
        let scale = (dims.dpi as f32 / 72.0).max(1.0);
        let pt = |v: f32| (v * scale).round();

        let style = &self.opts.style;

        let tab_bar_h = if term_window.show_tab_bar {
            term_window.tab_bar_pixel_height().unwrap_or(0.0)
        } else {
            0.0
        };
        let (top_bar_h, bottom_bar_h) = if term_window.config.tab_bar_at_bottom {
            (0.0, tab_bar_h)
        } else {
            (tab_bar_h, 0.0)
        };
        let os_border = term_window.get_os_border();
        let pane_top = top_bar_h + os_border.top.get() as f32;
        let pane_bottom = (dims.pixel_height as f32 - bottom_bar_h - os_border.bottom.get() as f32)
            .max(pane_top + 1.0);
        let pane_h = (pane_bottom - pane_top).max(1.0);
        let win_w = dims.pixel_width as f32;

        // Default palette fallback when caller omits style fields.
        let def_bg = term_window.config.command_palette_bg_color.to_linear();
        let def_fg = term_window.config.command_palette_fg_color.to_linear();
        let bg_color = rgba_or(style.bg_color, def_bg);
        let border_color = rgba_or(
            style.border_color,
            LinearRgba::with_components(0.24, 0.20, 0.34, 1.0),
        );
        let scrim_color = rgba_or(
            style.scrim_color,
            LinearRgba::with_components(0.01, 0.008, 0.02, 0.72),
        );
        let prompt_bg = style.prompt_bg_color.map(|c| c.to_linear());
        let prompt_border = rgba_or(
            style.prompt_border_color,
            LinearRgba::with_components(0.14, 0.11, 0.21, 1.0),
        );
        let prompt_fg = rgba_or(style.prompt_fg_color, def_fg);
        let prompt_icon_color = rgba_or(
            style.prompt_icon_color,
            LinearRgba::with_components(0.38, 0.34, 0.48, 1.0),
        );
        let placeholder_color = rgba_or(
            style.placeholder_color,
            LinearRgba::with_components(0.43, 0.39, 0.54, 1.0),
        );
        let ghost_color = rgba_or(
            style.ghost_color,
            LinearRgba::with_components(0.38, 0.34, 0.50, 1.0),
        );
        let cursor_color = rgba_or(
            style.cursor_color,
            LinearRgba::with_components(0.88, 0.11, 0.28, 1.0),
        );
        let match_fg = rgba_or(
            style.match_fg_color,
            LinearRgba::with_components(0.65, 0.55, 0.98, 1.0),
        );

        let row_bg = style.row_bg_color.map(|c| c.to_linear());
        let row_closed_bg = style.row_closed_bg_color.map(|c| c.to_linear());
        let row_hover_bg = style.row_hover_bg_color.map(|c| c.to_linear());
        let row_divider = style.row_divider_color.map(|c| c.to_linear());
        let row_fg = rgba_or(style.row_fg_color, def_fg);
        let row_closed_fg = rgba_or(
            style.row_closed_fg_color,
            LinearRgba::with_components(0.49, 0.45, 0.60, 1.0),
        );
        let row_meta = rgba_or(
            style.row_meta_color,
            LinearRgba::with_components(0.43, 0.39, 0.53, 1.0),
        );

        let sel_bg = rgba_or(
            style.selected_bg_color,
            LinearRgba::with_components(0.14, 0.10, 0.22, 1.0),
        );
        let sel_fg = rgba_or(
            style.selected_fg_color,
            LinearRgba::with_components(1.0, 0.97, 1.0, 1.0),
        );
        let sel_meta = rgba_or(style.selected_meta_color, row_meta);
        let sel_detail = rgba_or(
            style.selected_detail_color,
            LinearRgba::with_components(0.72, 0.67, 0.84, 1.0),
        );
        let sel_border = style.selected_border_color.map(|c| c.to_linear());
        let sel_top_border = style.selected_top_border_color.map(|c| c.to_linear());
        let sel_left_border = style.selected_left_border_color.map(|c| c.to_linear());
        let sel_left_w = style.selected_left_border_width.map(pt).unwrap_or(0.0);

        let footer_bg = style.footer_bg_color.map(|c| c.to_linear());
        let footer_border = rgba_or(style.footer_border_color, prompt_border);
        let footer_fg = rgba_or(style.footer_fg_color, row_meta);
        let footer_key_fg = rgba_or(
            style.footer_key_color,
            LinearRgba::with_components(0.66, 0.62, 0.77, 1.0),
        );

        let border_w = pt(1.0).max(1.0);
        let top_border_w = style.top_border_width.map(pt).unwrap_or(border_w);
        let inset_x = style.inset_x.map(pt).unwrap_or(0.0);
        let corner_r = style.corner_size.map(pt).unwrap_or_else(|| pt(14.0));
        let row_shape = style.row_shape.unwrap_or(style.shape);
        let row_corner_r = style.row_corner_size.map(pt).unwrap_or_else(|| pt(10.0));
        let list_pad_x = style.list_padding_x.map(pt).unwrap_or_else(|| pt(12.0));
        let list_pad_y = style.list_padding_y.map(pt).unwrap_or_else(|| pt(9.0));
        let row_gap = style.row_gap.map(pt).unwrap_or_else(|| pt(5.0));
        let row_pad_x = style.row_padding_x.map(pt).unwrap_or_else(|| pt(15.0));
        let row_pad_y = style.row_padding_y.map(pt).unwrap_or_else(|| pt(8.5));

        let modal_w = pt(style.width.unwrap_or(560.0))
            .min((win_w - pt(36.0)).max(pt(280.0)))
            .round();
        let inner_x0 = border_w + inset_x;
        let inner_w = (modal_w - 2.0 * inner_x0).max(pt(200.0));

        let prompt_line_h = prompt_metrics.cell_size.height as f32;
        let title_line_h = title_metrics.cell_size.height as f32;
        let meta_line_h = meta_metrics.cell_size.height as f32;

        let prompt_pad_y = pt(12.0);
        let prompt_pad_x = if inset_x > 0.0 { pt(6.0) } else { pt(18.0) };
        let prompt_h = (prompt_line_h + 2.0 * prompt_pad_y).max(pt(44.0)).round();

        let footer_pad_y = pt(9.0);
        let footer_pad_x = prompt_pad_x;
        let footer_h = (meta_line_h + 2.0 * footer_pad_y).max(pt(32.0)).round();

        let base_row_h = (title_line_h + 2.0 * row_pad_y).max(pt(34.0)).round();
        let detail_gap = pt(4.0);
        let detail_extra_h = detail_gap + meta_line_h + pt(3.0);

        // Adapt visible row budget to window height so modal always fits inside pane area.
        let avail_list_h =
            (pane_h - pt(48.0) - prompt_h - footer_h - 2.0 * list_pad_y - detail_extra_h)
                .max(base_row_h);
        let rows_that_fit = ((avail_list_h + row_gap) / (base_row_h + row_gap))
            .floor()
            .max(1.0) as usize;
        let max_rows = style.max_rows.unwrap_or(8).min(rows_that_fit).max(1);
        *self.max_rows_on_screen.borrow_mut() = max_rows;
        self.clamp_scroll();

        self.ensure_matches();
        let query_str = self.query.borrow().clone();
        let matches_borrow = self.matches.borrow();
        let rows = &matches_borrow.as_ref().unwrap().rows;
        let selected_row = *self.selected_row.borrow();
        let top_row = *self.top_row.borrow();

        let any_pips = self
            .opts
            .items
            .iter()
            .any(|i| !i.pips.is_empty() || i.pips_empty_dash);
        let pip_track_w = if any_pips {
            pt(style.pip_track_width.unwrap_or(48.0))
        } else {
            0.0
        };
        let pip_w = pt(style.pip_width.unwrap_or(3.5)).max(2.0);
        let pip_gap = pt(3.0).max(2.0);
        let pip_slanted = style.pip_slanted.unwrap_or(row_shape == PickerShape::Slant);
        let pip_rounded = style
            .pip_rounded
            .unwrap_or(row_shape == PickerShape::Rounded);
        let pip_dash_color = rgba_or(
            style.pip_dash_color,
            LinearRgba::with_components(0.29, 0.25, 0.38, 1.0),
        );

        let mut inner_elems: Vec<ComputedElement> = Vec::new();
        let mut y = top_border_w;

        // ── 1. Prompt Band ────────────────────────────────────────────────
        if let Some(pbg) = prompt_bg {
            let p_corners = if style.shape == PickerShape::Rounded {
                let r = (corner_r - border_w).max(0.0);
                Some(Corners {
                    top_left: SizedPoly {
                        width: Dimension::Pixels(r),
                        height: Dimension::Pixels(r),
                        poly: TOP_LEFT_ROUNDED_CORNER,
                    },
                    top_right: SizedPoly {
                        width: Dimension::Pixels(r),
                        height: Dimension::Pixels(r),
                        poly: TOP_RIGHT_ROUNDED_CORNER,
                    },
                    bottom_left: SizedPoly::none(),
                    bottom_right: SizedPoly::none(),
                })
            } else if style.shape == PickerShape::Slant {
                let r = (corner_r - border_w).max(0.0);
                Some(Corners {
                    top_left: SizedPoly {
                        width: Dimension::Pixels(r),
                        height: Dimension::Pixels(r),
                        poly: SLANT_TOP_LEFT,
                    },
                    top_right: SizedPoly::none(),
                    bottom_left: SizedPoly::none(),
                    bottom_right: SizedPoly::none(),
                })
            } else {
                None
            };
            inner_elems.push(Self::compute_rect_element(
                term_window,
                &fonts.prompt,
                &prompt_metrics,
                inner_x0,
                y,
                inner_w,
                prompt_h,
                100,
                ElementColors {
                    border: BorderColor::new(pbg),
                    bg: pbg.into(),
                    text: LinearRgba::TRANSPARENT.into(),
                },
                None,
                BoxDimension::default(),
                p_corners,
                None,
            )?);
        }

        // Bottom divider under prompt
        inner_elems.push(Self::compute_poly_element(
            term_window,
            &fonts.meta,
            &meta_metrics,
            inner_x0,
            y + prompt_h - border_w,
            inner_w,
            border_w,
            100,
            SOLID_RECT_POLY,
            1,
            prompt_border,
        )?);

        let mut px = inner_x0 + prompt_pad_x;
        let prompt_text_y = y + ((prompt_h - prompt_line_h) / 2.0).round();

        // Prompt icon (custom glyph such as ">" or native vector magnifying glass)
        if let Some(icon_txt) = &style.prompt_icon {
            let icon_el = Self::compute_text_element(
                term_window,
                &fonts.prompt,
                &prompt_metrics,
                px,
                prompt_text_y,
                pt(28.0),
                100,
                icon_txt.clone(),
                prompt_icon_color,
            )?;
            px += icon_el.bounds.width() + pt(8.0);
            inner_elems.push(icon_el);
        } else {
            let icon_sz = pt(13.0);
            let icon_y = y + ((prompt_h - icon_sz) / 2.0).round();
            inner_elems.push(Self::compute_poly_element(
                term_window,
                &fonts.prompt,
                &prompt_metrics,
                px,
                icon_y,
                icon_sz,
                icon_sz,
                100,
                SEARCH_ICON_POLY,
                pt(1.5).max(1.0) as isize,
                prompt_icon_color,
            )?);
            px += icon_sz + pt(10.0);
        }

        // Right-aligned prompt counter / shortcut hint
        let right_prompt_str = if !query_str.is_empty() {
            let selectable_total = self.opts.items.iter().filter(|i| !i.header).count();
            let selectable_matched = rows
                .iter()
                .filter(|r| !self.opts.items[r.item_idx].header)
                .count();
            format!("{selectable_matched}/{selectable_total}")
        } else {
            self.opts.prompt_right.clone().unwrap_or_default()
        };
        let mut prompt_right_edge = inner_x0 + inner_w - prompt_pad_x;
        if !right_prompt_str.is_empty() {
            let pr_el = Self::compute_text_element(
                term_window,
                &fonts.meta,
                &meta_metrics,
                0.0,
                y + ((prompt_h - meta_line_h) / 2.0).round(),
                pt(140.0),
                100,
                right_prompt_str,
                placeholder_color,
            )?;
            let rw = pr_el.bounds.width();
            let mut pr_el = pr_el;
            pr_el.translate(euclid::vec2(prompt_right_edge - rw, 0.0));
            prompt_right_edge -= rw + pt(10.0);
            inner_elems.push(pr_el);
        }

        // Optional breadcrumb prefix (for drill-down depth mode)
        if let Some(bc) = &self.opts.breadcrumb {
            if !bc.is_empty() {
                let bc_color = rgba_or(self.opts.breadcrumb_color, match_fg);
                let bc_el = Self::compute_text_element(
                    term_window,
                    &fonts.prompt,
                    &prompt_metrics,
                    px,
                    prompt_text_y,
                    (prompt_right_edge - px).max(pt(40.0)),
                    100,
                    format!("{bc} › "),
                    bc_color,
                )?;
                px += bc_el.bounds.width();
                inner_elems.push(bc_el);
            }
        }

        let avail_input_w = (prompt_right_edge - px).max(pt(40.0));
        let cursor_is_block = matches!(style.cursor_style, Some(PickerCursorStyle::Block));
        let cursor_w = if cursor_is_block {
            pt(7.0)
        } else {
            pt(1.5).max(2.0)
        };
        let cursor_h = if cursor_is_block {
            (prompt_line_h * 0.82).round()
        } else {
            (prompt_line_h * 0.92).round()
        };
        let cursor_y = y + ((prompt_h - cursor_h) / 2.0).round();

        if query_str.is_empty() {
            inner_elems.push(Self::compute_poly_element(
                term_window,
                &fonts.prompt,
                &prompt_metrics,
                px,
                cursor_y,
                cursor_w,
                cursor_h,
                101,
                SOLID_RECT_POLY,
                1,
                cursor_color,
            )?);
            let ph_x = px + cursor_w + pt(4.0);
            let placeholder = self
                .opts
                .placeholder
                .as_deref()
                .unwrap_or("Filter…")
                .to_string();
            let max_ph_cols = ((prompt_right_edge - ph_x)
                / (prompt_metrics.cell_size.width as f32).max(1.0))
            .floor()
            .max(1.0) as usize;
            inner_elems.push(Self::compute_text_element(
                term_window,
                &fonts.prompt,
                &prompt_metrics,
                ph_x,
                prompt_text_y,
                (prompt_right_edge - ph_x).max(1.0),
                100,
                truncate_with_ellipsis(&placeholder, max_ph_cols),
                placeholder_color,
            )?);
        } else {
            let max_q_cols = (avail_input_w / (prompt_metrics.cell_size.width as f32).max(1.0))
                .floor()
                .max(1.0) as usize;
            let q_disp = truncate_with_ellipsis(&query_str, max_q_cols);
            let q_el = Self::compute_text_element(
                term_window,
                &fonts.prompt,
                &prompt_metrics,
                px,
                prompt_text_y,
                avail_input_w,
                100,
                q_disp,
                prompt_fg,
            )?;
            let cx = px + q_el.bounds.width() + pt(1.0);
            inner_elems.push(q_el);

            inner_elems.push(Self::compute_poly_element(
                term_window,
                &fonts.prompt,
                &prompt_metrics,
                cx,
                cursor_y,
                cursor_w,
                cursor_h,
                101,
                SOLID_RECT_POLY,
                1,
                cursor_color,
            )?);

            if let Some(ghost) = ghost_completion(&query_str, rows, &self.opts.items) {
                let gx = cx + cursor_w + pt(1.0);
                let rem_w = prompt_right_edge - gx;
                if rem_w > pt(16.0) {
                    let max_g_cols = (rem_w / (prompt_metrics.cell_size.width as f32).max(1.0))
                        .floor()
                        .max(1.0) as usize;
                    inner_elems.push(Self::compute_text_element(
                        term_window,
                        &fonts.prompt,
                        &prompt_metrics,
                        gx,
                        prompt_text_y,
                        rem_w,
                        100,
                        truncate_with_ellipsis(ghost, max_g_cols),
                        ghost_color,
                    )?);
                }
            }
        }

        y += prompt_h;

        // ── 2. List Rows ──────────────────────────────────────────────────
        y += list_pad_y;
        let row_x = inner_x0 + list_pad_x;
        let row_w = (inner_w - 2.0 * list_pad_x).max(pt(160.0));

        let visible_end = (top_row + max_rows).min(rows.len());
        if rows.is_empty() {
            let empty_msg = self
                .opts
                .empty_text
                .as_deref()
                .unwrap_or("No matches — Esc to clear")
                .to_string();
            let empty_h = pt(54.0);
            let el = Self::compute_text_element(
                term_window,
                &fonts.meta,
                &meta_metrics,
                0.0,
                y + ((empty_h - meta_line_h) / 2.0).round(),
                row_w,
                100,
                empty_msg,
                placeholder_color,
            )?;
            let ew = el.bounds.width();
            let mut el = el;
            el.translate(euclid::vec2(row_x + ((row_w - ew) / 2.0).max(0.0), 0.0));
            inner_elems.push(el);
            y += empty_h;
        } else {
            let prefix_col_w = if style.selected_prefix.is_some() {
                pt(15.0)
            } else {
                0.0
            };

            for (vis_idx, display_idx) in (top_row..visible_end).enumerate() {
                if vis_idx > 0 {
                    y += row_gap;
                }
                let matched = &rows[display_idx];
                let item = &self.opts.items[matched.item_idx];
                let matched_sub = matched.sub_idx.and_then(|si| item.sub_items.get(si));
                let is_sel = display_idx == selected_row && !item.header;
                let has_detail = is_sel
                    && (matched_sub.is_some()
                        || item.detail_text.is_some()
                        || item.detail_prefix.is_some()
                        || item.detail_right.is_some());

                if item.header {
                    let hdr_h = (meta_line_h + pt(10.0)).round();
                    inner_elems.push(Self::compute_text_element(
                        term_window,
                        &fonts.meta,
                        &meta_metrics,
                        row_x + row_pad_x,
                        y + pt(6.0),
                        row_w - 2.0 * row_pad_x,
                        100,
                        item.label.to_uppercase(),
                        placeholder_color,
                    )?);
                    y += hdr_h;
                    continue;
                }

                let this_row_h = if has_detail {
                    base_row_h + detail_extra_h
                } else {
                    base_row_h
                };

                let r_bg = if is_sel {
                    sel_bg
                } else if item.dimmed {
                    row_closed_bg.or(row_bg).unwrap_or(LinearRgba::TRANSPARENT)
                } else {
                    row_bg.unwrap_or(LinearRgba::TRANSPARENT)
                };
                let r_hover = if is_sel { None } else { row_hover_bg };
                let r_border = if is_sel { sel_border } else { None };
                let r_top_border = if is_sel { sel_top_border } else { None };
                let r_left_border = if is_sel { sel_left_border } else { None };
                let r_left_w = if is_sel && r_left_border.is_some() {
                    sel_left_w
                } else {
                    0.0
                };
                let is_last_visible = display_idx + 1 == visible_end;
                let r_div = if !is_last_visible && row_shape == PickerShape::Square {
                    row_divider
                } else {
                    None
                };

                Self::push_panel(
                    &mut inner_elems,
                    term_window,
                    &fonts.title,
                    &title_metrics,
                    row_x,
                    y,
                    row_w,
                    this_row_h,
                    100,
                    row_shape,
                    row_corner_r,
                    true,
                    r_bg,
                    r_hover,
                    border_w,
                    r_border,
                    0.0,
                    r_top_border,
                    r_left_w,
                    r_left_border,
                    if r_div.is_some() { border_w } else { 0.0 },
                    r_div,
                    Some(UIItemType::PickerRow(PickerHit {
                        display_idx,
                        item_idx: matched.item_idx,
                        sub_idx: matched.sub_idx,
                    })),
                )?;

                let content_x0 = row_x + row_pad_x;
                let content_x1 = row_x + row_w - row_pad_x;
                let main_y = y + row_pad_y;
                let main_center_y = main_y + title_line_h / 2.0;
                let main_meta_y = (main_center_y - meta_line_h / 2.0).round();

                // ── Right Metadata (fixed pip track + right-aligned checkout + right_tag)
                let mut left_limit = content_x1;

                if pip_track_w > 0.0 {
                    let pip_x0 = content_x1 - pip_track_w;
                    left_limit = pip_x0 - pt(12.0);
                    if !item.pips.is_empty() {
                        let mut cur_px = pip_x0;
                        let pip_poly = if pip_slanted {
                            SLANT_PIP_POLY
                        } else if pip_rounded {
                            ROUNDED_PIP_POLY
                        } else {
                            SOLID_RECT_POLY
                        };
                        let draw_w = if pip_slanted { pip_w * 1.45 } else { pip_w };
                        let step_x = pip_w + pip_gap;

                        for pip in &item.pips {
                            let ph = pt(pip.height.unwrap_or(11.5)).max(pt(4.0));
                            let py = (main_center_y - ph / 2.0).round();
                            let pcol = if is_sel && pip.quiet {
                                style
                                    .selected_quiet_pip_color
                                    .map(|c| c.to_linear())
                                    .unwrap_or_else(|| pip.color.to_linear())
                            } else {
                                pip.color.to_linear()
                            };
                            if is_sel {
                                if let Some(pb) = style.selected_pip_border_color {
                                    let pad = pt(1.0).max(1.0);
                                    inner_elems.push(Self::compute_poly_element(
                                        term_window,
                                        &fonts.meta,
                                        &meta_metrics,
                                        cur_px - pad,
                                        py - pad,
                                        draw_w + 2.0 * pad,
                                        ph + 2.0 * pad,
                                        100,
                                        pip_poly,
                                        1,
                                        pb.to_linear(),
                                    )?);
                                }
                            }
                            inner_elems.push(Self::compute_poly_element(
                                term_window,
                                &fonts.meta,
                                &meta_metrics,
                                cur_px,
                                py,
                                draw_w,
                                ph,
                                101,
                                pip_poly,
                                1,
                                pcol,
                            )?);
                            cur_px += step_x;
                        }
                        if let Some(more) = &item.pips_overflow {
                            if !more.is_empty() {
                                let more_col = if is_sel { sel_meta } else { row_meta };
                                inner_elems.push(Self::compute_text_element(
                                    term_window,
                                    &fonts.meta,
                                    &meta_metrics,
                                    cur_px + pt(1.0),
                                    main_meta_y,
                                    (content_x1 - cur_px).max(pt(16.0)),
                                    101,
                                    more.clone(),
                                    more_col,
                                )?);
                            }
                        }
                    } else if item.pips_empty_dash {
                        let dash_w = pt(10.0);
                        let dash_h = pt(1.5).max(1.0);
                        let dash_col = if is_sel { sel_meta } else { pip_dash_color };
                        inner_elems.push(Self::compute_poly_element(
                            term_window,
                            &fonts.meta,
                            &meta_metrics,
                            pip_x0,
                            (main_center_y - dash_h / 2.0).round(),
                            dash_w,
                            dash_h,
                            101,
                            SOLID_RECT_POLY,
                            1,
                            dash_col,
                        )?);
                    }
                }

                if let Some(rt) = &item.right_text {
                    if !rt.is_empty() {
                        let meta_col = if is_sel { sel_meta } else { row_meta };
                        let mut el = Self::compute_text_element(
                            term_window,
                            &fonts.meta,
                            &meta_metrics,
                            0.0,
                            main_meta_y,
                            pt(120.0),
                            101,
                            rt.clone(),
                            meta_col,
                        )?;
                        let w = el.bounds.width();
                        el.translate(euclid::vec2(left_limit - w, 0.0));
                        left_limit -= w + pt(10.0);
                        inner_elems.push(el);
                    }
                }

                if let Some(rtag) = &item.right_tag {
                    if !rtag.is_empty() {
                        let rtag_col =
                            if is_sel && style.selected_invert_detail_accent.unwrap_or(false) {
                                sel_fg
                            } else {
                                rgba_or(
                                    item.right_tag_color,
                                    LinearRgba::with_components(0.22, 0.74, 0.97, 1.0),
                                )
                            };
                        let mut el = Self::compute_text_element(
                            term_window,
                            &fonts.meta,
                            &meta_metrics,
                            0.0,
                            main_meta_y,
                            pt(80.0),
                            101,
                            rtag.clone(),
                            rtag_col,
                        )?;
                        let w = el.bounds.width();
                        el.translate(euclid::vec2(left_limit - w, 0.0));
                        left_limit -= w + pt(10.0);
                        inner_elems.push(el);
                    }
                }

                // ── Left Title + Inline Tag ───────────────────────────────
                let mut lx = content_x0;
                if let Some(pref) = &style.selected_prefix {
                    if is_sel {
                        inner_elems.push(Self::compute_text_element(
                            term_window,
                            &fonts.title,
                            &title_metrics,
                            lx,
                            main_y,
                            prefix_col_w,
                            101,
                            pref.clone(),
                            sel_fg,
                        )?);
                    }
                    lx += prefix_col_w;
                }

                // Measure optional inline tag first so we reserve space cleanly if it fits.
                let tag_el = if let Some(tag) = &item.tag {
                    if !tag.is_empty() {
                        let tag_col =
                            if is_sel && style.selected_invert_detail_accent.unwrap_or(false) {
                                sel_meta
                            } else {
                                rgba_or(item.tag_color, match_fg)
                            };
                        Some(Self::compute_text_element(
                            term_window,
                            &fonts.meta,
                            &meta_metrics,
                            0.0,
                            main_meta_y,
                            pt(72.0),
                            101,
                            tag.clone(),
                            tag_col,
                        )?)
                    } else {
                        None
                    }
                } else {
                    None
                };
                let tag_reserve = tag_el
                    .as_ref()
                    .map(|e| e.bounds.width() + pt(7.0))
                    .unwrap_or(0.0);

                let avail_title_w = (left_limit - lx - tag_reserve - pt(6.0)).max(pt(40.0));
                let title_fg = if is_sel {
                    sel_fg
                } else if item.dimmed {
                    row_closed_fg
                } else {
                    row_fg
                };
                let raw_title = if style.row_uppercase {
                    item.label.to_uppercase()
                } else {
                    item.label.clone()
                };
                let approx_cols = (avail_title_w
                    / (title_metrics.cell_size.width as f32 * 0.72).max(1.0))
                .floor()
                .max(3.0) as usize;
                let disp_title = truncate_with_ellipsis(&raw_title, approx_cols);
                let title_truncated = disp_title != raw_title;
                let title_hi_indices: &[u32] =
                    if is_sel && style.selected_invert_detail_accent.unwrap_or(false) {
                        &[]
                    } else {
                        &matched.label_indices
                    };

                // Render title runs: highlight fuzzy-matched characters when filtering.
                let mut title_x = Self::push_highlighted_runs(
                    &mut inner_elems,
                    term_window,
                    &fonts.title,
                    &title_metrics,
                    lx,
                    main_y,
                    avail_title_w,
                    101,
                    &disp_title,
                    title_truncated,
                    title_hi_indices,
                    title_fg,
                    match_fg,
                )?;

                if let Some(mut tel) = tag_el {
                    let tx = title_x + pt(7.0);
                    if tx + tel.bounds.width() <= left_limit {
                        let tw = tel.bounds.width();
                        tel.translate(euclid::vec2(tx, 0.0));
                        inner_elems.push(tel);
                        title_x = tx + tw;
                    }
                }

                // On unselected rows that matched via a sub-item (e.g. an open tab name),
                // show the matched sub-item inline with highlighted characters so every row
                // makes its match reason visible at a glance.
                if !is_sel {
                    if let Some(sub) = matched_sub {
                        let mut hx = title_x + pt(10.0);
                        if hx + pt(36.0) <= left_limit {
                            if let Some(sp) = &sub.prefix {
                                if !sp.is_empty() {
                                    let el = Self::compute_text_element(
                                        term_window,
                                        &fonts.meta,
                                        &meta_metrics,
                                        hx,
                                        main_meta_y,
                                        (left_limit - hx).max(1.0),
                                        101,
                                        sp.clone(),
                                        row_meta,
                                    )?;
                                    if hx + el.bounds.width() + pt(20.0) <= left_limit {
                                        hx += el.bounds.width() + pt(5.0);
                                        inner_elems.push(el);
                                    }
                                }
                            }
                            let avail_hint_w = left_limit - hx - pt(6.0);
                            if avail_hint_w >= pt(20.0) {
                                let max_cols = (avail_hint_w
                                    / (meta_metrics.cell_size.width as f32).max(1.0))
                                .floor()
                                .max(2.0) as usize;
                                let disp_sub = truncate_with_ellipsis(&sub.text, max_cols);
                                let sub_trunc = disp_sub != sub.text;
                                let _ = Self::push_highlighted_runs(
                                    &mut inner_elems,
                                    term_window,
                                    &fonts.meta,
                                    &meta_metrics,
                                    hx,
                                    main_meta_y,
                                    avail_hint_w,
                                    101,
                                    &disp_sub,
                                    sub_trunc,
                                    &matched.sub_indices,
                                    row_meta,
                                    match_fg,
                                )?;
                            }
                        }
                    }
                }

                // ── Selected-Row Expandable Detail Subtitle ───────────────
                if has_detail {
                    let sub_y = main_y + title_line_h + detail_gap;
                    let invert_accent = style.selected_invert_detail_accent.unwrap_or(false);
                    let mut sub_right_x = content_x1;

                    let det_right = matched_sub
                        .and_then(|s| s.right.as_deref())
                        .or(item.detail_right.as_deref());
                    let det_right_tag = matched_sub
                        .and_then(|s| s.right_tag.as_deref())
                        .or(item.detail_right_tag.as_deref());
                    let det_right_tag_color = matched_sub
                        .and_then(|s| s.right_tag_color)
                        .or(item.detail_right_tag_color);
                    let det_prefix = matched_sub
                        .and_then(|s| s.prefix.as_deref())
                        .or(item.detail_prefix.as_deref());
                    let det_prefix_color = matched_sub
                        .and_then(|s| s.prefix_color)
                        .or(item.detail_prefix_color);
                    let det_tag = match matched_sub {
                        Some(s) => s.tag.as_deref(),
                        None => item.detail_tag.as_deref(),
                    };
                    let det_text = matched_sub
                        .map(|s| s.text.as_str())
                        .or(item.detail_text.as_deref());

                    if let Some(dr) = det_right {
                        if !dr.is_empty() {
                            let mut el = Self::compute_text_element(
                                term_window,
                                &fonts.meta,
                                &meta_metrics,
                                0.0,
                                sub_y,
                                pt(150.0),
                                101,
                                dr.to_string(),
                                sel_meta,
                            )?;
                            let w = el.bounds.width();
                            el.translate(euclid::vec2(sub_right_x - w, 0.0));
                            sub_right_x -= w + pt(8.0);
                            inner_elems.push(el);
                        }
                    }

                    if let Some(drt) = det_right_tag {
                        if !drt.is_empty() {
                            let col = if invert_accent {
                                sel_fg
                            } else {
                                rgba_or(
                                    det_right_tag_color,
                                    LinearRgba::with_components(0.22, 0.74, 0.97, 1.0),
                                )
                            };
                            let mut el = Self::compute_text_element(
                                term_window,
                                &fonts.meta,
                                &meta_metrics,
                                0.0,
                                sub_y,
                                pt(80.0),
                                101,
                                drt.to_string(),
                                col,
                            )?;
                            let w = el.bounds.width();
                            el.translate(euclid::vec2(sub_right_x - w, 0.0));
                            sub_right_x -= w + pt(8.0);
                            inner_elems.push(el);
                        }
                    }

                    let mut sx = content_x0;
                    if let Some(dp) = det_prefix {
                        if !dp.is_empty() {
                            let dp_col = if invert_accent {
                                sel_fg
                            } else {
                                rgba_or(det_prefix_color, match_fg)
                            };
                            let el = Self::compute_text_element(
                                term_window,
                                &fonts.meta,
                                &meta_metrics,
                                sx,
                                sub_y,
                                pt(64.0),
                                101,
                                dp.to_string(),
                                dp_col,
                            )?;
                            sx += el.bounds.width() + pt(7.0);
                            inner_elems.push(el);
                        }
                    }
                    if let Some(dt) = det_tag {
                        if !dt.is_empty() {
                            let el = Self::compute_text_element(
                                term_window,
                                &fonts.meta,
                                &meta_metrics,
                                sx,
                                sub_y,
                                pt(56.0),
                                101,
                                dt.to_uppercase(),
                                sel_meta,
                            )?;
                            sx += el.bounds.width() + pt(7.0);
                            inner_elems.push(el);
                        }
                    }
                    if let Some(dtxt) = det_text {
                        if !dtxt.is_empty() {
                            let avail_sub_w = (sub_right_x - sx - pt(6.0)).max(pt(24.0));
                            let max_cols = (avail_sub_w
                                / (meta_metrics.cell_size.width as f32).max(1.0))
                            .floor()
                            .max(2.0) as usize;
                            let disp_det = truncate_with_ellipsis(dtxt, max_cols);
                            let det_trunc = disp_det != dtxt;
                            let sub_indices: &[u32] = if matched_sub.is_some() {
                                &matched.sub_indices
                            } else {
                                &[]
                            };
                            let (base_col, hi_col) = if invert_accent {
                                if sub_indices.is_empty() {
                                    (sel_fg, sel_fg)
                                } else {
                                    (sel_meta, sel_fg)
                                }
                            } else {
                                let dcol = if matched_sub.is_some() {
                                    sel_detail
                                } else {
                                    rgba_or(item.detail_text_color, sel_detail)
                                };
                                (dcol, match_fg)
                            };
                            let _ = Self::push_highlighted_runs(
                                &mut inner_elems,
                                term_window,
                                &fonts.meta,
                                &meta_metrics,
                                sx,
                                sub_y,
                                avail_sub_w,
                                101,
                                &disp_det,
                                det_trunc,
                                sub_indices,
                                base_col,
                                hi_col,
                            )?;
                        }
                    }
                }

                y += this_row_h;
            }
        }
        y += list_pad_y;

        // ── 3. Footer Band ────────────────────────────────────────────────
        if let Some(fbg) = footer_bg {
            let f_corners = if style.shape == PickerShape::Rounded {
                let r = (corner_r - border_w).max(0.0);
                Some(Corners {
                    top_left: SizedPoly::none(),
                    top_right: SizedPoly::none(),
                    bottom_left: SizedPoly {
                        width: Dimension::Pixels(r),
                        height: Dimension::Pixels(r),
                        poly: BOTTOM_LEFT_ROUNDED_CORNER,
                    },
                    bottom_right: SizedPoly {
                        width: Dimension::Pixels(r),
                        height: Dimension::Pixels(r),
                        poly: BOTTOM_RIGHT_ROUNDED_CORNER,
                    },
                })
            } else if style.shape == PickerShape::Slant {
                let r = (corner_r - border_w).max(0.0);
                Some(Corners {
                    top_left: SizedPoly::none(),
                    top_right: SizedPoly::none(),
                    bottom_left: SizedPoly::none(),
                    bottom_right: SizedPoly {
                        width: Dimension::Pixels(r),
                        height: Dimension::Pixels(r),
                        poly: SLANT_BOTTOM_RIGHT,
                    },
                })
            } else {
                None
            };
            inner_elems.push(Self::compute_rect_element(
                term_window,
                &fonts.meta,
                &meta_metrics,
                inner_x0,
                y,
                inner_w,
                footer_h,
                100,
                ElementColors {
                    border: BorderColor::new(fbg),
                    bg: fbg.into(),
                    text: LinearRgba::TRANSPARENT.into(),
                },
                None,
                BoxDimension::default(),
                f_corners,
                None,
            )?);
        }

        // Top hairline above footer
        inner_elems.push(Self::compute_poly_element(
            term_window,
            &fonts.meta,
            &meta_metrics,
            inner_x0,
            y,
            inner_w,
            border_w,
            100,
            SOLID_RECT_POLY,
            1,
            footer_border,
        )?);

        let foot_text_y = y + ((footer_h - meta_line_h) / 2.0).round();
        let active_left_hints: &[PickerFooterHint] = rows
            .get(selected_row)
            .and_then(|r| {
                let item = &self.opts.items[r.item_idx];
                r.sub_idx
                    .and_then(|si| item.sub_items.get(si))
                    .and_then(|s| s.footer_left.as_deref())
                    .or(item.footer_left.as_deref())
            })
            .unwrap_or(&self.opts.footer_left);

        let mut fx_right = inner_x0 + inner_w - footer_pad_x;
        for hint in self.opts.footer_right.iter().rev() {
            let k_txt = if style.footer_bracket_keys {
                format!("[{}]", hint.key)
            } else {
                hint.key.clone()
            };
            let lbl_col = rgba_or(hint.color, footer_fg);
            let k_col = rgba_or(hint.key_color.or(hint.color), footer_key_fg);

            let mut lbl_el = Self::compute_text_element(
                term_window,
                &fonts.meta,
                &meta_metrics,
                0.0,
                foot_text_y,
                pt(120.0),
                101,
                hint.label.clone(),
                lbl_col,
            )?;
            let lw = lbl_el.bounds.width();
            lbl_el.translate(euclid::vec2(fx_right - lw, 0.0));
            fx_right -= lw + pt(4.0);
            inner_elems.push(lbl_el);

            let mut k_el = Self::compute_text_element(
                term_window,
                &fonts.meta,
                &meta_metrics,
                0.0,
                foot_text_y,
                pt(64.0),
                101,
                k_txt,
                k_col,
            )?;
            let kw = k_el.bounds.width();
            k_el.translate(euclid::vec2(fx_right - kw, 0.0));
            fx_right -= kw + pt(14.0);
            inner_elems.push(k_el);
        }

        let mut fx_left = inner_x0 + footer_pad_x;
        for hint in active_left_hints {
            let k_txt = if style.footer_bracket_keys {
                format!("[{}]", hint.key)
            } else {
                hint.key.clone()
            };
            let lbl_col = rgba_or(hint.color, footer_fg);
            let k_col = rgba_or(hint.key_color.or(hint.color), footer_key_fg);

            if fx_left + pt(40.0) > fx_right {
                break;
            }
            let k_el = Self::compute_text_element(
                term_window,
                &fonts.meta,
                &meta_metrics,
                fx_left,
                foot_text_y,
                (fx_right - fx_left).max(1.0),
                101,
                k_txt,
                k_col,
            )?;
            fx_left += k_el.bounds.width() + pt(4.0);
            inner_elems.push(k_el);

            if fx_left + pt(16.0) > fx_right {
                break;
            }
            let lbl_el = Self::compute_text_element(
                term_window,
                &fonts.meta,
                &meta_metrics,
                fx_left,
                foot_text_y,
                (fx_right - fx_left).max(1.0),
                101,
                hint.label.clone(),
                lbl_col,
            )?;
            fx_left += lbl_el.bounds.width() + pt(14.0);
            inner_elems.push(lbl_el);
        }

        y += footer_h + border_w;
        let modal_h = y.round();

        // Center horizontally and place slightly above vertical center (Spotlight balance).
        let modal_x = ((win_w - modal_w) / 2.0).round().max(pt(8.0));
        let modal_y = (pane_top + ((pane_h - modal_h) * 0.36).max(pt(12.0)))
            .min((pane_bottom - modal_h - pt(10.0)).max(pane_top + pt(6.0)))
            .round();

        let mut out: Vec<ComputedElement> = Vec::with_capacity(inner_elems.len() + 4);

        // Layer 0: Scrim over panes (keeps tab bar uncovered and clickable).
        out.push(Self::compute_rect_element(
            term_window,
            &fonts.meta,
            &meta_metrics,
            0.0,
            pane_top,
            win_w,
            pane_h,
            98,
            ElementColors {
                border: BorderColor::default(),
                bg: scrim_color.into(),
                text: LinearRgba::TRANSPARENT.into(),
            },
            None,
            BoxDimension::default(),
            None,
            Some(UIItemType::PickerScrim),
        )?);

        // Layer 1: Outer modal card shell.
        Self::push_panel(
            &mut out,
            term_window,
            &fonts.meta,
            &meta_metrics,
            modal_x,
            modal_y,
            modal_w,
            modal_h,
            99,
            style.shape,
            corner_r,
            false,
            bg_color,
            None,
            border_w,
            Some(border_color),
            top_border_w,
            style.top_border_color.map(|c| c.to_linear()),
            0.0,
            None,
            0.0,
            None,
            Some(UIItemType::PickerModal),
        )?;

        // Layer 2: Translated inner prompt, rows, pips, and footer.
        let shift = euclid::vec2(modal_x, modal_y);
        for mut el in inner_elems {
            el.translate(shift);
            out.push(el);
        }

        Ok(out)
    }
}

impl Modal for PickerModal {
    fn perform_assignment(&self, assignment: &KeyAssignment, term_window: &mut TermWindow) -> bool {
        match assignment {
            KeyAssignment::PasteFrom(source) => {
                term_window.paste_into_panel(source, Self::paste_text);
                true
            }
            // Allow global app lifecycle shortcuts; swallow all pane/tab-mutating
            // assignments (ClearScrollback, CloseCurrentPane, ActivateTab, etc.)
            // while the modal holds focus.
            KeyAssignment::QuitApplication
            | KeyAssignment::Hide
            | KeyAssignment::HideApplication
            | KeyAssignment::ToggleFullScreen
            | KeyAssignment::ReloadConfiguration => false,
            _ => true,
        }
    }

    fn mouse_event(&self, _event: MouseEvent, _term_window: &mut TermWindow) -> anyhow::Result<()> {
        Ok(())
    }

    fn composed_text(&self, text: &str, term_window: &mut TermWindow) -> bool {
        let clean = sanitize_paste_text(text);
        if !clean.is_empty() {
            self.query.borrow_mut().push_str(&clean);
            self.ensure_matches();
            term_window.invalidate_modal();
        }
        true
    }

    fn unfocuses_pane(&self) -> bool {
        true
    }

    fn key_down(
        &self,
        key: KeyCode,
        mods: KeyModifiers,
        term_window: &mut TermWindow,
    ) -> anyhow::Result<bool> {
        if key.is_modifier() {
            return Ok(false);
        }

        // Custom bindings take precedence so callers can override Escape (e.g.
        // pop drill-down) or bind Cmd+Enter, Right/LeftArrow, Alt+1..9, etc.
        if let Some(binding) = match_key_binding(&self.opts.keys, key, mods) {
            let name = binding.name.clone();
            let keep_open = binding.keep_open;
            self.fire_action(&name, keep_open, term_window);
            return Ok(true);
        }

        let mods = mods.remove_positional_mods();
        match (key, mods) {
            (KeyCode::Escape, KeyModifiers::NONE) | (KeyCode::Char('g'), KeyModifiers::CTRL) => {
                term_window.cancel_modal();
                return Ok(true);
            }
            (KeyCode::UpArrow, KeyModifiers::NONE)
            | (KeyCode::Char('p'), KeyModifiers::CTRL)
            | (KeyCode::Char('k'), KeyModifiers::CTRL) => {
                self.move_by(-1);
            }
            (KeyCode::DownArrow, KeyModifiers::NONE)
            | (KeyCode::Char('n'), KeyModifiers::CTRL)
            | (KeyCode::Char('j'), KeyModifiers::CTRL) => {
                self.move_by(1);
            }
            (KeyCode::PageUp, KeyModifiers::NONE) => {
                let page = (*self.max_rows_on_screen.borrow()).max(1) as isize;
                self.move_by(-page);
            }
            (KeyCode::PageDown, KeyModifiers::NONE) => {
                let page = (*self.max_rows_on_screen.borrow()).max(1) as isize;
                self.move_by(page);
            }
            (KeyCode::Home, KeyModifiers::NONE) => {
                self.ensure_matches();
                let matches = self.matches.borrow();
                let rows = &matches.as_ref().unwrap().rows;
                *self.selected_row.borrow_mut() = first_selectable(rows, &self.opts.items);
                drop(matches);
                self.clamp_scroll();
            }
            (KeyCode::End, KeyModifiers::NONE) => {
                self.ensure_matches();
                let matches = self.matches.borrow();
                let rows = &matches.as_ref().unwrap().rows;
                let last = rows
                    .iter()
                    .rposition(|r| !self.opts.items[r.item_idx].header)
                    .unwrap_or(0);
                *self.selected_row.borrow_mut() = last;
                drop(matches);
                self.clamp_scroll();
            }
            (KeyCode::Tab, KeyModifiers::NONE) => {
                self.ensure_matches();
                let completion = {
                    let q = self.query.borrow();
                    let matches = self.matches.borrow();
                    ghost_completion(&q, &matches.as_ref().unwrap().rows, &self.opts.items)
                        .map(str::to_string)
                };
                if let Some(suffix) = completion {
                    self.query.borrow_mut().push_str(&suffix);
                    self.ensure_matches();
                }
            }
            (KeyCode::Enter, KeyModifiers::NONE) => {
                self.fire_action("enter", false, term_window);
                return Ok(true);
            }
            (KeyCode::Backspace, KeyModifiers::NONE) => {
                self.query.borrow_mut().pop();
                self.ensure_matches();
            }
            (KeyCode::Backspace, KeyModifiers::ALT) | (KeyCode::Char('w'), KeyModifiers::CTRL) => {
                delete_last_word(&mut self.query.borrow_mut());
                self.ensure_matches();
            }
            (KeyCode::Backspace, KeyModifiers::SUPER)
            | (KeyCode::Char('u'), KeyModifiers::CTRL) => {
                self.query.borrow_mut().clear();
                self.ensure_matches();
            }
            (KeyCode::Char(c), KeyModifiers::NONE) | (KeyCode::Char(c), KeyModifiers::SHIFT) => {
                if !c.is_control() {
                    self.query.borrow_mut().push(c);
                    self.ensure_matches();
                }
            }
            // Let Cmd+V / Cmd+Q / Cmd+H reach perform_assignment; swallow other
            // non-modifier keys so nothing leaks into the unfocused pane.
            (_, m) if m.intersects(Modifiers::SUPER) => return Ok(false),
            _ => return Ok(true),
        }

        term_window.invalidate_modal();
        Ok(true)
    }

    fn computed_element(
        &self,
        term_window: &mut TermWindow,
    ) -> anyhow::Result<Ref<'_, [ComputedElement]>> {
        if self.element.borrow().is_none() {
            let elems = self.compute(term_window)?;
            self.element.borrow_mut().replace(elems);
        }
        Ok(Ref::map(self.element.borrow(), |v| {
            v.as_ref().unwrap().as_slice()
        }))
    }

    fn reconfigure(&self, term_window: &mut TermWindow) {
        self.element.borrow_mut().take();
        // A fallback font arriving invalidates the layout. Replacing its
        // LoadedFont here would also discard that pending fallback and
        // restart the lookup on every redraw.
        let stale = self.fonts.borrow().as_ref().is_some_and(|fonts| {
            !fonts.inputs.matches(
                &term_window.config,
                term_window.fonts.get_dpi(),
                term_window.fonts.get_font_scale(),
            )
        });
        if stale {
            self.fonts.borrow_mut().take();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::convert::TryFrom;
    use wezterm_dynamic::{FromDynamic, FromDynamicOptions, Value};

    fn item(id: &str, label: &str, search_text: Option<&str>) -> PickerItem {
        PickerItem {
            id: Some(id.to_string()),
            label: label.to_string(),
            search_text: search_text.map(str::to_string),
            ..Default::default()
        }
    }

    fn header(label: &str) -> PickerItem {
        PickerItem {
            label: label.to_string(),
            header: true,
            ..Default::default()
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_picker_click_cannot_select_another_item_or_subitem_at_the_same_position() {
        let hit = PickerHit {
            display_idx: 0,
            item_idx: 1,
            sub_idx: Some(2),
        };
        let mut rows = [MatchedRow {
            item_idx: 1,
            sub_idx: Some(2),
            label_indices: vec![],
            sub_indices: vec![],
        }];
        assert!(hit.matches(&rows, 0, 1));
        assert!(!hit.matches(&rows, 1, 1));
        rows[0].sub_idx = Some(3);
        assert!(!hit.matches(&rows, 0, 1));
        rows[0].sub_idx = Some(2);
        rows[0].item_idx = 0;
        assert!(!hit.matches(&rows, 0, 1));
        assert!(!hit.matches(&[], 0, 1));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn visual_rows_keep_the_exact_matching_child_without_actions() {
        let mut project = item("project", "tools", None);
        project.sub_items = vec![
            PickerSubItem {
                id: Some("first".into()),
                text: "reading".into(),
                ..Default::default()
            },
            PickerSubItem {
                id: Some("second".into()),
                text: "reading".into(),
                ..Default::default()
            },
        ];
        let live = PickerModal::new(PickerOptions {
            action: KeyAssignment::EmitEvent("original".into()),
            items: vec![project],
            placeholder: None,
            prompt_right: None,
            breadcrumb: None,
            breadcrumb_color: None,
            initial_query: Some("read".into()),
            initial_selected_id: Some("project".into()),
            empty_text: None,
            keys: vec![],
            footer_left: vec![],
            footer_right: vec![],
            style: PickerStyle::default(),
        })
        .unwrap();
        let view = live.presentation();
        assert_eq!(view.rows[0].sub_idx, Some(0));
        assert_eq!(view.query, "read");
        assert!(view.check_measurements(1, 0));
        assert!(!view.check_measurements(0, 0));
        let received: PickerOptions =
            super::super::scene::resolve_display(&view.style_and_items).unwrap();
        assert_eq!(received.action, KeyAssignment::Nop);
        assert!(received.keys.is_empty());
        assert_eq!(received.items[0].id, None);
        assert_eq!(received.items[0].sub_items[0].id, None);
        assert_eq!(live.opts.items[0].sub_items[0].id.as_deref(), Some("first"));
        assert!(matches!(live.opts.action, KeyAssignment::EmitEvent(_)));
    }

    #[test]
    fn picker_font_inputs_track_overrides_even_with_the_same_generation() {
        let config = config::ConfigHandle::default_config();
        let inputs = FontInputs {
            config: config.clone(),
            dpi: 144,
            scale: 1.,
        };
        assert!(inputs.matches(&config.clone(), 144, 1.));
        assert!(!inputs.matches(&config, 72, 1.));
        assert!(!inputs.matches(&config, 144, 1.2));
        let other = config::ConfigHandle::default_config();
        assert_eq!(config.generation(), other.generation());
        assert!(!inputs.matches(&other, 144, 1.));
    }

    #[test]
    fn empty_query_preserves_order_and_headers() {
        let items = vec![
            header("Open"),
            item("a", "alpha-market", None),
            item("b", "terminal", None),
        ];
        let matched = compute_matches("", &items);
        let ids: Vec<usize> = matched.iter().map(|m| m.item_idx).collect();
        assert_eq!(ids, vec![0, 1, 2]);
    }

    #[test]
    fn ranks_exact_then_prefix_then_fuzzy_then_search_text() {
        let items = vec![
            item("other", "blackboard", Some("mentions ter work")),
            item("fuzzy", "t-e-r-m-i-n-a-l", None),
            item("prefix", "terminal-extra", None),
            item("exact", "ter", None),
        ];
        let matched = compute_matches("ter", &items);
        let ids: Vec<&str> = matched
            .iter()
            .map(|m| items[m.item_idx].id.as_deref().unwrap())
            .collect();
        assert_eq!(ids, vec!["exact", "prefix", "fuzzy", "other"]);
        assert_eq!(matched[0].label_indices, vec![0, 1, 2]);
    }

    #[test]
    fn slash_scope_filters_label_and_search_text() {
        let items = vec![
            item("dm", "alpha-market", Some("slot 1 slot 2 steam")),
            item("dl", "dotfiles", Some("plain zsh")),
        ];
        let matched = compute_matches("al/s2", &items);
        assert_eq!(matched.len(), 1);
        assert_eq!(items[matched[0].item_idx].id.as_deref(), Some("dm"));
    }

    #[test]
    fn scope_text_only_matches_after_slash_and_lines_do_not_cross_match() {
        let mut repo_a = item("a", "terminal", Some("pass\nredesign\ndiscord"));
        repo_a.scope_text = Some("wt pixel-bars\nwt client-orders".to_string());
        let mut repo_b = item("b", "pico", None);
        repo_b.scope_text = Some(String::new());
        let items = vec![repo_a, repo_b];

        // Plain query must not match across lines in search_text or into scope_text.
        let plain = compute_matches("pico", &items);
        assert_eq!(plain.len(), 1);
        assert_eq!(items[plain[0].item_idx].id.as_deref(), Some("b"));

        // Single-line search_text match still works cleanly.
        let by_tab = compute_matches("discord", &items);
        assert_eq!(by_tab.len(), 1);
        assert_eq!(items[by_tab[0].item_idx].id.as_deref(), Some("a"));

        // Slash scope searches scope_text per line without cross-line matches.
        let scoped_ok = compute_matches("ter/pixel", &items);
        assert_eq!(scoped_ok.len(), 1);
        assert_eq!(items[scoped_ok[0].item_idx].id.as_deref(), Some("a"));

        let scoped_cross = compute_matches("ter/pico", &items);
        assert!(scoped_cross.is_empty());

        // Empty scope_text does not match leading slash scopes.
        let leading = compute_matches("/pixel", &items);
        assert_eq!(leading.len(), 1);
        assert_eq!(items[leading[0].item_idx].id.as_deref(), Some("a"));
    }

    #[test]
    fn sub_items_rank_word_prefix_above_fuzzy_label_and_return_highlight_indices() {
        let mut proj_open = item("dm", "alpha-market", None);
        proj_open.sub_items = vec![
            PickerSubItem {
                id: Some("tab:1:17".into()),
                text: "home redesign".into(),
                prefix: Some("#18".into()),
                ..Default::default()
            },
            PickerSubItem {
                id: Some("tab:1:19".into()),
                text: "posthog".into(),
                prefix: Some("#20".into()),
                ..Default::default()
            },
        ];
        let closed_fuzzy = item("hb", "homebrew-de", None);
        let prefix_label = item("rl", "red-ledger", None);
        let items = vec![closed_fuzzy, proj_open, prefix_label];

        // "red": prefix label (red-ledger, tier 3) > word-prefix sub_item (home redesign, tier 2)
        // > scattered fuzzy label (homebrew-de, tier 1).
        let matched = compute_matches("red", &items);
        let ids: Vec<&str> = matched
            .iter()
            .map(|m| items[m.item_idx].id.as_deref().unwrap())
            .collect();
        assert_eq!(ids, vec!["rl", "dm", "hb"]);
        assert_eq!(matched[0].sub_idx, None);
        assert_eq!(matched[1].sub_idx, Some(0));
        assert_eq!(matched[1].sub_indices, vec![5, 6, 7]); // "red" inside "home redesign"
        assert_eq!(matched[2].sub_idx, None);

        // "posthog": matches sub_items[1] directly with exact char indices 0..7.
        let ph = compute_matches("posthog", &items);
        assert_eq!(ph.len(), 1);
        assert_eq!(items[ph[0].item_idx].id.as_deref(), Some("dm"));
        assert_eq!(ph[0].sub_idx, Some(1));
        assert_eq!(ph[0].sub_indices, vec![0, 1, 2, 3, 4, 5, 6]);
        // Ghost completion must not fire on sub_item matches.
        assert_eq!(ghost_completion("posthog", &ph, &items), None);
    }

    #[test]
    fn query_words_may_split_between_label_and_sub_item_and_highlight_both() {
        let mut project = item("uttr", "uttr", None);
        project.sub_items = vec![
            PickerSubItem {
                id: Some("tab:1:57:98".into()),
                text: "t58 left  p98  cc4  uttr".into(),
                ..Default::default()
            },
            PickerSubItem {
                id: Some("tab:1:57:99".into()),
                text: "t58 right  p99  cx  review".into(),
                ..Default::default()
            },
        ];
        let mut unrelated = item("term", "terminal", None);
        unrelated.sub_items = vec![PickerSubItem {
            id: Some("tab:1:2:5".into()),
            text: "t3  p5  cc4  shell".into(),
            ..Default::default()
        }];
        let items = vec![unrelated, project];

        // Both words are in the row, and "uttr" is also the label: highlight it there.
        let both = compute_matches("uttr cc4", &items);
        assert_eq!(both.len(), 1);
        assert_eq!(items[both[0].item_idx].id.as_deref(), Some("uttr"));
        assert_eq!(both[0].sub_idx, Some(0));
        assert_eq!(both[0].label_indices, vec![0, 1, 2, 3]);
        assert_eq!(both[0].sub_indices, vec![15, 16, 17, 20, 21, 22, 23]);

        // "uttr" only in the label, "cx" only in the row.
        let split = compute_matches("uttr cx", &items);
        assert_eq!(split.len(), 1);
        assert_eq!(split[0].sub_idx, Some(1));
        assert_eq!(split[0].label_indices, vec![0, 1, 2, 3]);
        assert_eq!(split[0].sub_indices, vec![16, 17]);

        // A negated word must be absent from the label as well as the row.
        assert!(compute_matches("cx !uttr", &items).is_empty());
    }

    #[test]
    fn whole_word_matches_rank_above_word_prefix_matches() {
        fn sub(text: &str) -> PickerSubItem {
            PickerSubItem {
                text: text.into(),
                ..Default::default()
            }
        }
        let mut longer = item("longer", "alpha", None);
        longer.sub_items = vec![sub("t14  p100  shell")];
        let mut whole = item("whole", "beta", None);
        whole.sub_items = vec![sub("t15  p7  shell"), sub("t1 right  p10  shell")];
        let items = vec![longer, whole];

        // Both rows start a word with the query; the row where it is the
        // whole word comes first, though it is listed later.
        for query in ["t1", "p10", "t1 shell"] {
            let rows = compute_matches(query, &items);
            let ids: Vec<&str> = rows
                .iter()
                .map(|m| items[m.item_idx].id.as_deref().unwrap())
                .collect();
            assert_eq!(ids, vec!["whole", "longer"], "query {query:?}");
            assert_eq!(rows[0].sub_idx, Some(1), "query {query:?}");
        }

        // The same holds between labels that both start with the query.
        let labels = vec![
            item("t14", "t14  build", None),
            item("t1", "t1  shell", None),
        ];
        let rows = compute_matches("t1", &labels);
        assert_eq!(labels[rows[0].item_idx].id.as_deref(), Some("t1"));
    }

    #[test]
    fn ghost_completion_only_for_strict_prefix_without_slash() {
        let items = vec![item("t", "terminal", None), item("f", "fract-ai", None)];
        let matched = compute_matches("ter", &items);
        assert_eq!(ghost_completion("ter", &matched, &items), Some("minal"));
        assert_eq!(ghost_completion("TER", &matched, &items), Some("minal"));
        assert_eq!(ghost_completion("terminal", &matched, &items), None);
        assert_eq!(ghost_completion("ter/s", &matched, &items), None);
        assert_eq!(ghost_completion("", &matched, &items), None);
    }

    #[test]
    fn selection_movement_skips_headers_and_clamps() {
        let items = vec![
            header("Open"),
            item("a", "alpha", None),
            header("Closed"),
            item("b", "beta", None),
        ];
        let matched = compute_matches("", &items);
        assert_eq!(first_selectable(&matched, &items), 1);
        assert_eq!(move_selection_skipping_headers(1, 1, &matched, &items), 3);
        assert_eq!(move_selection_skipping_headers(3, 1, &matched, &items), 3);
        assert_eq!(move_selection_skipping_headers(3, -1, &matched, &items), 1);
        assert_eq!(move_selection_skipping_headers(1, -1, &matched, &items), 1);
    }

    #[test]
    fn match_key_binding_handles_mods_and_case() {
        let bindings = vec![
            PickerKeyBinding {
                key: DeferredKeyCode::try_from("Enter").unwrap(),
                mods: KeyModifiers::SUPER,
                name: "new_tab".to_string(),
                keep_open: false,
            },
            PickerKeyBinding {
                key: DeferredKeyCode::try_from("S").unwrap(),
                mods: KeyModifiers::SHIFT | KeyModifiers::ALT,
                name: "cycle_theme".to_string(),
                keep_open: true,
            },
            PickerKeyBinding {
                key: DeferredKeyCode::try_from("1").unwrap(),
                mods: KeyModifiers::ALT,
                name: "alt_1".to_string(),
                keep_open: false,
            },
        ];
        assert_eq!(
            match_key_binding(&bindings, KeyCode::Enter, KeyModifiers::SUPER)
                .map(|b| b.name.as_str()),
            Some("new_tab")
        );
        assert_eq!(
            match_key_binding(
                &bindings,
                KeyCode::Char('S'),
                KeyModifiers::SHIFT | KeyModifiers::LEFT_ALT
            )
            .map(|b| b.name.as_str()),
            Some("cycle_theme")
        );
        assert_eq!(
            match_key_binding(&bindings, KeyCode::Char('1'), KeyModifiers::RIGHT_ALT)
                .map(|b| b.name.as_str()),
            Some("alt_1")
        );
        assert!(match_key_binding(&bindings, KeyCode::Enter, KeyModifiers::NONE).is_none());
    }

    #[test]
    fn sanitize_paste_keeps_first_line_without_controls() {
        assert_eq!(
            sanitize_paste_text("\n  terminal\x07 \nsecond line"),
            "terminal"
        );
        assert_eq!(sanitize_paste_text("   \n\t  "), "");
    }

    #[test]
    fn picker_options_deserializes_with_pips_and_defaults() {
        let mut obj = std::collections::BTreeMap::new();
        obj.insert(
            Value::String("action".into()),
            KeyAssignment::EmitEvent("test-picker".into()).to_dynamic(),
        );
        let mut row = std::collections::BTreeMap::new();
        row.insert(
            Value::String("label".into()),
            Value::String("terminal".into()),
        );
        let mut pip = std::collections::BTreeMap::new();
        pip.insert(
            Value::String("color".into()),
            Value::String("#FF3B6B".into()),
        );
        row.insert(
            Value::String("pips".into()),
            Value::Array(vec![Value::Object(pip.into())].into()),
        );
        obj.insert(
            Value::String("items".into()),
            Value::Array(vec![Value::Object(row.into())].into()),
        );
        let opts =
            PickerOptions::from_dynamic(&Value::Object(obj.into()), FromDynamicOptions::default())
                .expect("PickerOptions should deserialize");
        assert_eq!(opts.items.len(), 1);
        assert_eq!(opts.items[0].pips.len(), 1);
        assert_eq!(opts.style.shape, PickerShape::Rounded);
    }
}
