//! A 2D paginated card-grid modal driven from Lua (`window:show_card_grid`).
//!
//! Renders a centered Mission Control-style card grid over the terminal panes
//! with a dimmed scrim while leaving the tab bar visible. Supports a hint-first
//! mode (single-key jumps for cards, per-card secondary actions, header actions,
//! and bottom dock items) alongside a `/`-triggered fuzzy filter mode, theme
//! shapes shared with `PickerModal`, uniform-height cards with wrapped folder
//! chips, pagination, and in-place replacement.
use crate::customglyph::{BlockAlpha, BlockCoord, Poly, PolyCommand, PolyStyle};
use crate::overlay::selector::{matcher_pattern, MATCHER};
use crate::termwindow::box_model::*;
use crate::termwindow::modal::Modal;
use crate::termwindow::picker::{
    delete_last_word, match_key_binding, rgba_or, sanitize_paste_text, truncate_with_ellipsis,
    PickerCursorStyle, PickerFooterHint, PickerKeyBinding, PickerModal, PickerShape,
    SEARCH_ICON_POLY, SOLID_RECT_POLY,
};
use crate::termwindow::{GuiWin, TermWindow, UIItemType};
use crate::utilsprites::RenderMetrics;
use config::keyassignment::{ClipboardPasteSource, KeyAssignment};
use config::{Dimension, RgbaColor, TextStyle};
use luahelper::impl_lua_conversion_dynamic;
use mux_lua::MuxPane;
use nucleo_matcher::Utf32Str;
use std::cell::{Ref, RefCell};
use std::rc::Rc;
use wezterm_dynamic::{FromDynamic, ToDynamic};
use wezterm_font::LoadedFont;
use wezterm_term::{KeyCode, KeyModifiers, MouseEvent};
use window::color::LinearRgba;
use window::{Modifiers, WindowOps};

const DOT_POLY: &[Poly] = &[Poly {
    path: &[PolyCommand::Circle {
        center: (BlockCoord::Frac(1, 2), BlockCoord::Frac(1, 2)),
        radius: BlockCoord::Frac(2, 5),
    }],
    intensity: BlockAlpha::Full,
    style: PolyStyle::Fill,
}];

#[derive(Debug, Clone, Default, PartialEq, FromDynamic, ToDynamic)]
pub struct CardGridChip {
    pub label: String,
    pub bg_color: Option<RgbaColor>,
    pub border_color: Option<RgbaColor>,
    pub fg_color: Option<RgbaColor>,
    pub dot_color: Option<RgbaColor>,
    pub accent: Option<String>,
    pub accent_color: Option<RgbaColor>,
}

#[derive(Debug, Clone, Default, PartialEq, FromDynamic, ToDynamic)]
pub struct CardGridCard {
    pub id: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub hint: Option<String>,
    pub state_label: Option<String>,
    pub state_bg_color: Option<RgbaColor>,
    pub state_fg_color: Option<RgbaColor>,
    pub meta: Option<String>,
    pub accent_color: Option<RgbaColor>,
    pub border_color: Option<RgbaColor>,
    pub bg_color: Option<RgbaColor>,
    #[dynamic(default)]
    pub dimmed: bool,
    #[dynamic(default)]
    pub chips: Vec<CardGridChip>,
    pub chips_overflow: Option<String>,
    pub footer: Option<String>,
    pub footer_color: Option<RgbaColor>,
    pub action_label: Option<String>,
    pub action_id: Option<String>,
    pub action_hint: Option<String>,
    #[dynamic(default)]
    pub action_keep_open: bool,
    pub search_text: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, FromDynamic, ToDynamic)]
pub struct CardGridHeaderAction {
    pub id: String,
    pub label: String,
    pub hint: Option<String>,
    #[dynamic(default)]
    pub keep_open: bool,
    pub bg_color: Option<RgbaColor>,
    pub fg_color: Option<RgbaColor>,
    pub border_color: Option<RgbaColor>,
}

#[derive(Debug, Clone, Default, PartialEq, FromDynamic, ToDynamic)]
pub struct CardGridDockItem {
    pub id: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub hint: Option<String>,
    pub status_label: Option<String>,
    pub status_color: Option<RgbaColor>,
    pub meta: Option<String>,
    pub footer: Option<String>,
    pub footer_color: Option<RgbaColor>,
    #[dynamic(default)]
    pub dimmed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, FromDynamic, ToDynamic)]
pub struct CardGridStyle {
    #[dynamic(default)]
    pub shape: PickerShape,
    pub card_shape: Option<PickerShape>,
    pub corner_size: Option<f32>,
    pub card_corner_size: Option<f32>,
    pub max_width: Option<f32>,
    pub max_cards_per_page: Option<usize>,
    pub columns: Option<usize>,
    pub card_height: Option<f32>,

    pub title_font: Option<TextStyle>,
    pub title_font_size: Option<f64>,
    pub prompt_font: Option<TextStyle>,
    pub prompt_font_size: Option<f64>,
    pub meta_font: Option<TextStyle>,
    pub meta_font_size: Option<f64>,

    pub scrim_color: Option<RgbaColor>,
    pub bg_color: Option<RgbaColor>,
    pub border_color: Option<RgbaColor>,
    pub top_border_color: Option<RgbaColor>,
    pub top_border_width: Option<f32>,

    pub header_bg_color: Option<RgbaColor>,
    pub header_border_color: Option<RgbaColor>,
    pub header_fg_color: Option<RgbaColor>,
    pub header_meta_color: Option<RgbaColor>,

    pub filter_bg_color: Option<RgbaColor>,
    pub filter_border_color: Option<RgbaColor>,
    pub filter_active_border_color: Option<RgbaColor>,
    pub filter_fg_color: Option<RgbaColor>,
    pub placeholder_color: Option<RgbaColor>,
    pub cursor_color: Option<RgbaColor>,
    pub cursor_style: Option<PickerCursorStyle>,

    pub card_bg_color: Option<RgbaColor>,
    pub card_hover_bg_color: Option<RgbaColor>,
    pub card_selected_bg_color: Option<RgbaColor>,
    pub card_border_color: Option<RgbaColor>,
    pub card_selected_border_color: Option<RgbaColor>,
    pub card_fg_color: Option<RgbaColor>,
    pub card_meta_color: Option<RgbaColor>,
    pub card_dimmed_fg_color: Option<RgbaColor>,

    pub chip_bg_color: Option<RgbaColor>,
    pub chip_border_color: Option<RgbaColor>,
    pub chip_fg_color: Option<RgbaColor>,

    pub hint_bg_color: Option<RgbaColor>,
    pub hint_border_color: Option<RgbaColor>,
    pub hint_fg_color: Option<RgbaColor>,

    pub button_bg_color: Option<RgbaColor>,
    pub button_hover_bg_color: Option<RgbaColor>,
    pub button_border_color: Option<RgbaColor>,
    pub button_fg_color: Option<RgbaColor>,

    pub dock_bg_color: Option<RgbaColor>,
    pub dock_border_color: Option<RgbaColor>,
    pub dock_item_bg_color: Option<RgbaColor>,
    pub dock_item_hover_bg_color: Option<RgbaColor>,
    pub dock_item_border_color: Option<RgbaColor>,
    pub dock_fg_color: Option<RgbaColor>,
    pub dock_meta_color: Option<RgbaColor>,

    pub footer_bg_color: Option<RgbaColor>,
    pub footer_border_color: Option<RgbaColor>,
    pub footer_fg_color: Option<RgbaColor>,
    pub footer_key_color: Option<RgbaColor>,
    #[dynamic(default)]
    pub footer_bracket_keys: bool,
}

#[derive(Debug, Clone, FromDynamic, ToDynamic)]
pub struct CardGridOptions {
    pub action: KeyAssignment,
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub filter_placeholder: Option<String>,
    pub empty_text: Option<String>,
    pub initial_query: Option<String>,
    #[dynamic(default)]
    pub initial_filter_active: bool,
    pub initial_selected_id: Option<String>,
    #[dynamic(default)]
    pub allow_empty_submit: bool,
    pub dock_title: Option<String>,
    #[dynamic(default)]
    pub cards: Vec<CardGridCard>,
    #[dynamic(default)]
    pub header_actions: Vec<CardGridHeaderAction>,
    #[dynamic(default)]
    pub dock_items: Vec<CardGridDockItem>,
    #[dynamic(default)]
    pub keys: Vec<PickerKeyBinding>,
    #[dynamic(default)]
    pub footer_left: Vec<PickerFooterHint>,
    #[dynamic(default)]
    pub footer_right: Vec<PickerFooterHint>,
    #[dynamic(default)]
    pub style: CardGridStyle,
}
impl_lua_conversion_dynamic!(CardGridOptions);

#[derive(Debug, Clone, PartialEq, FromDynamic, ToDynamic)]
pub struct CardGridResult {
    pub kind: String,
    pub id: Option<String>,
    pub action_id: Option<String>,
    pub query: String,
    pub index: Option<usize>,
}
impl_lua_conversion_dynamic!(CardGridResult);

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum KeyOutcome {
    Ignored,
    Unhandled,
    Redraw,
    Close,
    Emit {
        result: CardGridResult,
        keep_open: bool,
    },
}

struct MatchCache {
    query: String,
    indices: Vec<usize>,
}

struct CachedFonts {
    title: Rc<LoadedFont>,
    prompt: Rc<LoadedFont>,
    meta: Rc<LoadedFont>,
}

pub struct CardGridModal {
    event_name: String,
    opts: CardGridOptions,
    query: RefCell<String>,
    filter_active: RefCell<bool>,
    matches: RefCell<Option<MatchCache>>,
    selected: RefCell<usize>,
    page: RefCell<usize>,
    cols_on_screen: RefCell<usize>,
    per_page_on_screen: RefCell<usize>,
    element: RefCell<Option<Vec<ComputedElement>>>,
    fonts: RefCell<Option<CachedFonts>>,
}

fn hint_matches(hint: Option<&str>, ch: char) -> bool {
    let Some(h) = hint else {
        return false;
    };
    let mut chars = h.chars();
    match (chars.next(), chars.next()) {
        (Some(hc), None) => hc.eq_ignore_ascii_case(&ch),
        _ => false,
    }
}

fn compute_card_matches(query: &str, cards: &[CardGridCard]) -> Vec<usize> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return (0..cards.len()).collect();
    }

    let pattern = matcher_pattern(trimmed);
    let mut scored: Vec<(u32, usize)> = Vec::new();
    MATCHER.with(|cell| {
        let mut matcher = cell.borrow_mut();
        let mut buf = Vec::new();

        for (idx, card) in cards.iter().enumerate() {
            let mut best: Option<u32> = None;

            // Title gets a slight bonus so direct workspace name matches rank above chip hits.
            if let Some(s) = pattern.score(Utf32Str::new(&card.title, &mut buf), &mut matcher) {
                best = Some(s.saturating_add(32));
            }

            if let Some(sub) = card.subtitle.as_deref() {
                if let Some(s) = pattern.score(Utf32Str::new(sub, &mut buf), &mut matcher) {
                    let s = s.saturating_add(16);
                    best = Some(best.map_or(s, |b| b.max(s)));
                }
            }

            for chip in &card.chips {
                if let Some(s) = pattern.score(Utf32Str::new(&chip.label, &mut buf), &mut matcher) {
                    best = Some(best.map_or(s, |b| b.max(s)));
                }
            }

            if let Some(extra) = card.search_text.as_deref() {
                if let Some(s) = pattern.score(Utf32Str::new(extra, &mut buf), &mut matcher) {
                    best = Some(best.map_or(s, |b| b.max(s)));
                }
            }

            if let Some(score) = best {
                scored.push((score, idx));
            }
        }
    });

    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, idx)| idx).collect()
}

impl CardGridModal {
    pub fn new(opts: CardGridOptions) -> anyhow::Result<Self> {
        let event_name = match &opts.action {
            KeyAssignment::EmitEvent(name) => name.clone(),
            _ => {
                anyhow::bail!(
                    "show_card_grid requires action to be defined by wezterm.action_callback"
                )
            }
        };

        let initial_query = opts.initial_query.clone().unwrap_or_default();
        let filter_active = opts.initial_filter_active || !initial_query.is_empty();
        let indices = compute_card_matches(&initial_query, &opts.cards);
        let initial_sel = opts
            .initial_selected_id
            .as_deref()
            .and_then(|target| {
                indices
                    .iter()
                    .position(|&card_idx| opts.cards[card_idx].id == target)
            })
            .unwrap_or(0);
        let per_page = opts.style.max_cards_per_page.unwrap_or(6).max(1);
        let default_cols = opts.style.columns.unwrap_or(3).clamp(1, 4);
        let page = initial_sel / per_page;

        Ok(Self {
            event_name,
            opts,
            query: RefCell::new(initial_query.clone()),
            filter_active: RefCell::new(filter_active),
            matches: RefCell::new(Some(MatchCache {
                query: initial_query,
                indices,
            })),
            selected: RefCell::new(initial_sel),
            page: RefCell::new(page),
            cols_on_screen: RefCell::new(default_cols),
            per_page_on_screen: RefCell::new(per_page),
            element: RefCell::new(None),
            fonts: RefCell::new(None),
        })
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
            let indices = compute_card_matches(&query, &self.opts.cards);
            *self.selected.borrow_mut() = 0;
            *self.page.borrow_mut() = 0;
            self.matches.borrow_mut().replace(MatchCache {
                query: query.clone(),
                indices,
            });
        }
    }

    fn clamp_page_and_selection(&self) {
        self.ensure_matches();
        let len = self
            .matches
            .borrow()
            .as_ref()
            .map(|m| m.indices.len())
            .unwrap_or(0);
        let per_page = (*self.per_page_on_screen.borrow()).max(1);
        if len == 0 {
            *self.selected.borrow_mut() = 0;
            *self.page.borrow_mut() = 0;
            return;
        }
        let mut sel = self.selected.borrow_mut();
        if *sel >= len {
            *sel = len - 1;
        }
        *self.page.borrow_mut() = *sel / per_page;
    }

    fn step_page_pure(&self, delta: isize) -> bool {
        self.ensure_matches();
        let len = self
            .matches
            .borrow()
            .as_ref()
            .map(|m| m.indices.len())
            .unwrap_or(0);
        let per_page = (*self.per_page_on_screen.borrow()).max(1);
        let total_pages = (len + per_page - 1) / per_page;
        if total_pages <= 1 {
            return false;
        }
        let cur = *self.page.borrow();
        let next = (cur as isize + delta).clamp(0, (total_pages - 1) as isize) as usize;
        if next == cur {
            return false;
        }
        *self.page.borrow_mut() = next;
        let page_start = next * per_page;
        let offset = (*self.selected.borrow()) % per_page;
        *self.selected.borrow_mut() = (page_start + offset).min(len - 1);
        true
    }

    pub fn step_page(&self, delta: isize, term_window: &mut TermWindow) {
        if self.step_page_pure(delta) {
            term_window.invalidate_modal();
        }
    }

    pub fn focus_filter(&self, term_window: &mut TermWindow) {
        let mut active = self.filter_active.borrow_mut();
        if !*active {
            *active = true;
            drop(active);
            term_window.invalidate_modal();
        }
    }

    pub(crate) fn paste_text_pure(&self, raw: &str) -> bool {
        let clean = sanitize_paste_text(raw);
        if clean.is_empty() {
            return false;
        }
        *self.filter_active.borrow_mut() = true;
        self.query.borrow_mut().push_str(&clean);
        self.ensure_matches();
        true
    }

    pub fn paste_text(&self, raw: &str, term_window: &mut TermWindow) {
        if self.paste_text_pure(raw) {
            term_window.invalidate_modal();
        }
    }

    fn card_result(&self, display_idx: usize) -> Option<CardGridResult> {
        self.ensure_matches();
        let matches = self.matches.borrow();
        let card_idx = *matches.as_ref()?.indices.get(display_idx)?;
        let card = self.opts.cards.get(card_idx)?;
        Some(CardGridResult {
            kind: "card".to_string(),
            id: Some(card.id.clone()),
            action_id: None,
            query: self.query.borrow().clone(),
            index: Some(card_idx + 1),
        })
    }

    fn card_action_result(&self, display_idx: usize) -> Option<(CardGridResult, bool)> {
        self.ensure_matches();
        let matches = self.matches.borrow();
        let card_idx = *matches.as_ref()?.indices.get(display_idx)?;
        let card = self.opts.cards.get(card_idx)?;
        let action_id = card.action_id.as_ref()?.clone();
        Some((
            CardGridResult {
                kind: "card_action".to_string(),
                id: Some(card.id.clone()),
                action_id: Some(action_id),
                query: self.query.borrow().clone(),
                index: Some(card_idx + 1),
            },
            card.action_keep_open,
        ))
    }

    fn header_action_result(&self, idx: usize) -> Option<(CardGridResult, bool)> {
        let act = self.opts.header_actions.get(idx)?;
        Some((
            CardGridResult {
                kind: "header_action".to_string(),
                id: Some(act.id.clone()),
                action_id: None,
                query: self.query.borrow().clone(),
                index: Some(idx + 1),
            },
            act.keep_open,
        ))
    }

    fn dock_item_result(&self, idx: usize) -> Option<CardGridResult> {
        let item = self.opts.dock_items.get(idx)?;
        Some(CardGridResult {
            kind: "dock_item".to_string(),
            id: Some(item.id.clone()),
            action_id: None,
            query: self.query.borrow().clone(),
            index: Some(idx + 1),
        })
    }

    pub fn activate_card(&self, display_idx: usize, term_window: &mut TermWindow) {
        if let Some(result) = self.card_result(display_idx) {
            *self.selected.borrow_mut() = display_idx;
            self.clamp_page_and_selection();
            self.dispatch_result(result, false, term_window);
        }
    }

    pub fn activate_card_action(&self, display_idx: usize, term_window: &mut TermWindow) {
        if let Some((result, keep_open)) = self.card_action_result(display_idx) {
            self.dispatch_result(result, keep_open, term_window);
        }
    }

    pub fn activate_header_action(&self, idx: usize, term_window: &mut TermWindow) {
        if let Some((result, keep_open)) = self.header_action_result(idx) {
            self.dispatch_result(result, keep_open, term_window);
        }
    }

    pub fn activate_dock_item(&self, idx: usize, term_window: &mut TermWindow) {
        if let Some(result) = self.dock_item_result(idx) {
            self.dispatch_result(result, false, term_window);
        }
    }

    fn dispatch_result(
        &self,
        result: CardGridResult,
        keep_open: bool,
        term_window: &mut TermWindow,
    ) {
        let gui_win = GuiWin::new(term_window);
        let mux_pane = term_window
            .get_active_pane_or_overlay()
            .map(|p| MuxPane(p.pane_id()));
        let event_name = self.event_name.clone();

        if !keep_open {
            term_window.cancel_modal();
        }

        promise::spawn::spawn(async move {
            let _ = config::with_lua_config_on_main_thread(move |lua| async move {
                if let Some(lua) = lua {
                    let args = lua.pack_multi((gui_win, mux_pane, result))?;
                    if let Err(err) =
                        config::lua::emit_event(&lua, (event_name.clone(), args)).await
                    {
                        log::error!("while processing card_grid event {}: {:#}", event_name, err);
                    }
                }
                Ok(())
            })
            .await;
        })
        .detach();
    }

    pub(crate) fn handle_key_pure(&self, key: KeyCode, mods: KeyModifiers) -> KeyOutcome {
        if key.is_modifier() {
            return KeyOutcome::Unhandled;
        }

        if let Some(binding) = match_key_binding(&self.opts.keys, key, mods) {
            self.ensure_matches();
            let sel = *self.selected.borrow();
            let (id, index) = {
                let matches = self.matches.borrow();
                matches
                    .as_ref()
                    .and_then(|m| m.indices.get(sel).copied())
                    .map(|idx| (Some(self.opts.cards[idx].id.clone()), Some(idx + 1)))
                    .unwrap_or((None, None))
            };
            return KeyOutcome::Emit {
                result: CardGridResult {
                    kind: "key".to_string(),
                    id,
                    action_id: Some(binding.name.clone()),
                    query: self.query.borrow().clone(),
                    index,
                },
                keep_open: binding.keep_open,
            };
        }

        let mods = mods.remove_positional_mods();
        let filter_active = *self.filter_active.borrow();

        match (key, mods) {
            (KeyCode::Escape, KeyModifiers::NONE) | (KeyCode::Char('g'), KeyModifiers::CTRL) => {
                if filter_active {
                    *self.filter_active.borrow_mut() = false;
                    self.query.borrow_mut().clear();
                    self.ensure_matches();
                    return KeyOutcome::Redraw;
                }
                return KeyOutcome::Close;
            }
            (KeyCode::LeftArrow, KeyModifiers::NONE) => {
                self.ensure_matches();
                let mut sel = self.selected.borrow_mut();
                if *sel > 0 {
                    *sel -= 1;
                    drop(sel);
                    self.clamp_page_and_selection();
                    return KeyOutcome::Redraw;
                }
                return KeyOutcome::Ignored;
            }
            (KeyCode::RightArrow, KeyModifiers::NONE) => {
                self.ensure_matches();
                let len = self.matches.borrow().as_ref().unwrap().indices.len();
                let mut sel = self.selected.borrow_mut();
                if len > 0 && *sel + 1 < len {
                    *sel += 1;
                    drop(sel);
                    self.clamp_page_and_selection();
                    return KeyOutcome::Redraw;
                }
                return KeyOutcome::Ignored;
            }
            (KeyCode::UpArrow, KeyModifiers::NONE) | (KeyCode::Char('p'), KeyModifiers::CTRL) => {
                self.ensure_matches();
                let cols = (*self.cols_on_screen.borrow()).max(1);
                let mut sel = self.selected.borrow_mut();
                let next = sel.saturating_sub(cols);
                if next != *sel {
                    *sel = next;
                    drop(sel);
                    self.clamp_page_and_selection();
                    return KeyOutcome::Redraw;
                }
                return KeyOutcome::Ignored;
            }
            (KeyCode::DownArrow, KeyModifiers::NONE) | (KeyCode::Char('n'), KeyModifiers::CTRL) => {
                self.ensure_matches();
                let len = self.matches.borrow().as_ref().unwrap().indices.len();
                let cols = (*self.cols_on_screen.borrow()).max(1);
                let mut sel = self.selected.borrow_mut();
                if len > 0 {
                    let next = (*sel + cols).min(len - 1);
                    if next != *sel {
                        *sel = next;
                        drop(sel);
                        self.clamp_page_and_selection();
                        return KeyOutcome::Redraw;
                    }
                }
                return KeyOutcome::Ignored;
            }
            (KeyCode::Tab, KeyModifiers::NONE) => {
                self.ensure_matches();
                let len = self.matches.borrow().as_ref().unwrap().indices.len();
                if len > 1 {
                    let mut sel = self.selected.borrow_mut();
                    *sel = (*sel + 1) % len;
                    drop(sel);
                    self.clamp_page_and_selection();
                    return KeyOutcome::Redraw;
                }
                return KeyOutcome::Ignored;
            }
            (KeyCode::Tab, KeyModifiers::SHIFT) => {
                self.ensure_matches();
                let len = self.matches.borrow().as_ref().unwrap().indices.len();
                if len > 1 {
                    let mut sel = self.selected.borrow_mut();
                    *sel = if *sel == 0 { len - 1 } else { *sel - 1 };
                    drop(sel);
                    self.clamp_page_and_selection();
                    return KeyOutcome::Redraw;
                }
                return KeyOutcome::Ignored;
            }
            (KeyCode::PageDown, KeyModifiers::NONE) => {
                return if self.step_page_pure(1) {
                    KeyOutcome::Redraw
                } else {
                    KeyOutcome::Ignored
                };
            }
            (KeyCode::PageUp, KeyModifiers::NONE) => {
                return if self.step_page_pure(-1) {
                    KeyOutcome::Redraw
                } else {
                    KeyOutcome::Ignored
                };
            }
            (KeyCode::Enter, KeyModifiers::NONE) => {
                self.ensure_matches();
                let len = self.matches.borrow().as_ref().unwrap().indices.len();
                if len > 0 {
                    let sel = (*self.selected.borrow()).min(len - 1);
                    if let Some(result) = self.card_result(sel) {
                        return KeyOutcome::Emit {
                            result,
                            keep_open: false,
                        };
                    }
                } else if self.opts.allow_empty_submit {
                    let q = self.query.borrow().clone();
                    if !q.trim().is_empty() {
                        return KeyOutcome::Emit {
                            result: CardGridResult {
                                kind: "empty_submit".to_string(),
                                id: None,
                                action_id: None,
                                query: q,
                                index: None,
                            },
                            keep_open: false,
                        };
                    }
                }
                return KeyOutcome::Ignored;
            }
            (KeyCode::Backspace, KeyModifiers::NONE) if filter_active => {
                self.query.borrow_mut().pop();
                self.ensure_matches();
                return KeyOutcome::Redraw;
            }
            (KeyCode::Backspace, KeyModifiers::ALT) | (KeyCode::Char('w'), KeyModifiers::CTRL)
                if filter_active =>
            {
                delete_last_word(&mut self.query.borrow_mut());
                self.ensure_matches();
                return KeyOutcome::Redraw;
            }
            (KeyCode::Backspace, KeyModifiers::SUPER)
            | (KeyCode::Char('u'), KeyModifiers::CTRL)
                if filter_active =>
            {
                self.query.borrow_mut().clear();
                self.ensure_matches();
                return KeyOutcome::Redraw;
            }
            (KeyCode::Char(c), KeyModifiers::NONE) | (KeyCode::Char(c), KeyModifiers::SHIFT)
                if !c.is_control() =>
            {
                if filter_active {
                    self.query.borrow_mut().push(c);
                    self.ensure_matches();
                    return KeyOutcome::Redraw;
                }

                // Hint mode
                if c == '/' {
                    *self.filter_active.borrow_mut() = true;
                    return KeyOutcome::Redraw;
                }
                if c == ']' {
                    return if self.step_page_pure(1) {
                        KeyOutcome::Redraw
                    } else {
                        KeyOutcome::Ignored
                    };
                }
                if c == '[' {
                    return if self.step_page_pure(-1) {
                        KeyOutcome::Redraw
                    } else {
                        KeyOutcome::Ignored
                    };
                }

                self.ensure_matches();
                let per_page = (*self.per_page_on_screen.borrow()).max(1);
                let page_start = (*self.page.borrow()) * per_page;

                // 1. Visible page card hints
                let visible_hit = {
                    let matches = self.matches.borrow();
                    let indices = &matches.as_ref().unwrap().indices;
                    let page_end = (page_start + per_page).min(indices.len());
                    (page_start..page_end).find(|&disp| {
                        let card = &self.opts.cards[indices[disp]];
                        hint_matches(card.hint.as_deref(), c)
                    })
                };
                if let Some(disp) = visible_hit {
                    if let Some(result) = self.card_result(disp) {
                        return KeyOutcome::Emit {
                            result,
                            keep_open: false,
                        };
                    }
                }

                // 2. Selected card secondary action hint (e.g. 'p' for Park)
                let sel = *self.selected.borrow();
                let sel_action_hit = {
                    let matches = self.matches.borrow();
                    let indices = &matches.as_ref().unwrap().indices;
                    indices.get(sel).and_then(|&card_idx| {
                        let card = &self.opts.cards[card_idx];
                        if card.action_id.is_some() && hint_matches(card.action_hint.as_deref(), c)
                        {
                            Some(sel)
                        } else {
                            None
                        }
                    })
                };
                if let Some(disp) = sel_action_hit {
                    if let Some((result, keep_open)) = self.card_action_result(disp) {
                        return KeyOutcome::Emit { result, keep_open };
                    }
                }

                // 3. Header actions (e.g. 'n' for + New, 'r' for Reload GUI)
                if let Some(idx) = self
                    .opts
                    .header_actions
                    .iter()
                    .position(|a| hint_matches(a.hint.as_deref(), c))
                {
                    if let Some((result, keep_open)) = self.header_action_result(idx) {
                        return KeyOutcome::Emit { result, keep_open };
                    }
                }

                // 4. Dock items (e.g. '1', '2' for remote machines)
                if let Some(idx) = self
                    .opts
                    .dock_items
                    .iter()
                    .position(|d| hint_matches(d.hint.as_deref(), c))
                {
                    if let Some(result) = self.dock_item_result(idx) {
                        return KeyOutcome::Emit {
                            result,
                            keep_open: false,
                        };
                    }
                }

                return KeyOutcome::Ignored;
            }
            // Let Cmd+V / Cmd+Q / Cmd+H / Cmd+Shift+... reach perform_assignment.
            (_, m) if m.intersects(Modifiers::SUPER) => KeyOutcome::Unhandled,
            _ => KeyOutcome::Ignored,
        }
    }

    fn resolve_fonts(&self, term_window: &TermWindow) -> anyhow::Result<()> {
        if self.fonts.borrow().is_some() {
            return Ok(());
        }
        let style = &self.opts.style;
        let title = match (&style.title_font, style.title_font_size) {
            (Some(ts), Some(sz)) => term_window.fonts.load_font_with_size(ts, sz)?,
            (Some(ts), None) => term_window.fonts.load_font_with_size(ts, 14.0)?,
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
            style.prompt_font_size.unwrap_or(12.5),
        )?;
        let meta = term_window.fonts.load_font_with_size(
            style.meta_font.as_ref().unwrap_or(&mono_base),
            style.meta_font_size.unwrap_or(10.5),
        )?;
        self.fonts.borrow_mut().replace(CachedFonts {
            title,
            prompt,
            meta,
        });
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
        let shape = style.shape;
        let card_shape = style.card_shape.unwrap_or(shape);
        let corner_r = pt(style.corner_size.unwrap_or(12.0));
        let card_corner_r = pt(style.card_corner_size.unwrap_or(9.0));
        let pill_r = if shape == PickerShape::Square {
            0.0
        } else {
            pt(5.0)
        };
        let border_w = pt(1.0).max(1.0);
        let top_border_w = style.top_border_width.map(pt).unwrap_or(0.0);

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

        // Palette with Nocturnal Owl defaults matching PickerModal.
        let def_bg = term_window.config.command_palette_bg_color.to_linear();
        let def_fg = term_window.config.command_palette_fg_color.to_linear();
        let scrim_color = rgba_or(
            style.scrim_color,
            LinearRgba::with_components(0.02, 0.015, 0.04, 0.78),
        );
        let bg_color = rgba_or(style.bg_color, def_bg);
        let border_color = rgba_or(
            style.border_color,
            LinearRgba::with_components(0.22, 0.17, 0.32, 1.0),
        );
        let header_bg = rgba_or(
            style.header_bg_color,
            LinearRgba::with_components(0.06, 0.05, 0.09, 1.0),
        );
        let header_border = rgba_or(style.header_border_color, border_color);
        let header_fg = rgba_or(style.header_fg_color, def_fg);
        let header_meta = rgba_or(
            style.header_meta_color,
            LinearRgba::with_components(0.47, 0.43, 0.58, 1.0),
        );
        let filter_bg = rgba_or(
            style.filter_bg_color,
            LinearRgba::with_components(0.09, 0.07, 0.14, 1.0),
        );
        let filter_border = rgba_or(style.filter_border_color, border_color);
        let filter_active_border = rgba_or(
            style.filter_active_border_color,
            LinearRgba::with_components(0.65, 0.54, 0.98, 1.0),
        );
        let filter_fg = rgba_or(style.filter_fg_color, def_fg);
        let placeholder_fg = rgba_or(style.placeholder_color, header_meta);
        let cursor_color = rgba_or(
            style.cursor_color,
            LinearRgba::with_components(0.88, 0.11, 0.28, 1.0),
        );
        let card_bg = rgba_or(
            style.card_bg_color,
            LinearRgba::with_components(0.08, 0.06, 0.12, 1.0),
        );
        let card_hover_bg = rgba_or(
            style.card_hover_bg_color,
            LinearRgba::with_components(0.11, 0.09, 0.17, 1.0),
        );
        let card_sel_bg = rgba_or(
            style.card_selected_bg_color,
            LinearRgba::with_components(0.13, 0.10, 0.20, 1.0),
        );
        let card_border = rgba_or(style.card_border_color, border_color);
        let card_sel_border = rgba_or(
            style.card_selected_border_color,
            LinearRgba::with_components(0.65, 0.54, 0.98, 1.0),
        );
        let card_fg = rgba_or(style.card_fg_color, def_fg);
        let card_meta = rgba_or(style.card_meta_color, header_meta);
        let card_dim_fg = rgba_or(
            style.card_dimmed_fg_color,
            LinearRgba::with_components(0.62, 0.58, 0.74, 1.0),
        );
        let chip_bg = rgba_or(
            style.chip_bg_color,
            LinearRgba::with_components(0.12, 0.10, 0.18, 1.0),
        );
        let chip_border = rgba_or(
            style.chip_border_color,
            LinearRgba::with_components(0.20, 0.16, 0.28, 1.0),
        );
        let chip_fg = rgba_or(
            style.chip_fg_color,
            LinearRgba::with_components(0.82, 0.79, 0.92, 1.0),
        );
        let hint_bg = rgba_or(
            style.hint_bg_color,
            LinearRgba::with_components(0.18, 0.14, 0.28, 1.0),
        );
        let hint_border = rgba_or(style.hint_border_color, card_sel_border);
        let hint_fg = rgba_or(
            style.hint_fg_color,
            LinearRgba::with_components(0.96, 0.94, 1.0, 1.0),
        );
        let btn_bg = rgba_or(
            style.button_bg_color,
            LinearRgba::with_components(0.13, 0.10, 0.20, 1.0),
        );
        let btn_hover_bg = rgba_or(
            style.button_hover_bg_color,
            LinearRgba::with_components(0.19, 0.15, 0.29, 1.0),
        );
        let btn_border = rgba_or(style.button_border_color, border_color);
        let btn_fg = rgba_or(style.button_fg_color, card_fg);
        let dock_bg = rgba_or(
            style.dock_bg_color,
            LinearRgba::with_components(0.05, 0.04, 0.08, 1.0),
        );
        let dock_border = rgba_or(style.dock_border_color, border_color);
        let dock_item_bg = rgba_or(style.dock_item_bg_color, card_bg);
        let dock_item_hover_bg = rgba_or(style.dock_item_hover_bg_color, card_hover_bg);
        let dock_item_border = rgba_or(style.dock_item_border_color, card_border);
        let dock_fg = rgba_or(style.dock_fg_color, card_fg);
        let dock_meta = rgba_or(style.dock_meta_color, card_meta);
        let footer_bg = rgba_or(style.footer_bg_color, dock_bg);
        let footer_border = rgba_or(style.footer_border_color, border_color);
        let footer_fg = rgba_or(style.footer_fg_color, header_meta);
        let footer_key = rgba_or(style.footer_key_color, card_sel_border);

        let title_line_h = title_metrics.cell_size.height as f32;
        let prompt_line_h = prompt_metrics.cell_size.height as f32;
        let meta_line_h = meta_metrics.cell_size.height as f32;

        let desired_w = pt(style.max_width.unwrap_or(940.0));
        let modal_w = desired_w.min((win_w - pt(32.0)).max(pt(360.0)));
        let pad_x = pt(18.0);
        let content_w = (modal_w - 2.0 * pad_x).max(pt(240.0));

        self.ensure_matches();
        let query_str = self.query.borrow().clone();
        let filter_active = *self.filter_active.borrow();
        let total_matches = self.matches.borrow().as_ref().unwrap().indices.len();

        let cols = style.columns.unwrap_or_else(|| {
            if total_matches >= 5 && modal_w >= pt(760.0) {
                3
            } else if modal_w >= pt(480.0) {
                2
            } else {
                1
            }
        });
        let cols = cols.clamp(1, 4);

        let header_h = (prompt_line_h.max(title_line_h) + pt(26.0)).max(pt(52.0));
        let card_gap = pt(12.0);
        let grid_pad_y = pt(16.0);
        let card_h = pt(style.card_height.unwrap_or(152.0)).max(pt(116.0));
        let has_dock = !self.opts.dock_items.is_empty();
        let dock_h = if has_dock {
            (title_line_h + meta_line_h + pt(36.0)).max(pt(68.0))
        } else {
            0.0
        };
        let has_footer = !self.opts.footer_left.is_empty() || !self.opts.footer_right.is_empty();
        let footer_h = if has_footer {
            (meta_line_h + pt(16.0)).max(pt(30.0))
        } else {
            0.0
        };

        let max_per_page_cfg = style.max_cards_per_page.unwrap_or(6).max(1);
        let max_rows_cfg = ((max_per_page_cfg + cols - 1) / cols).max(1);
        let avail_grid_h =
            (pane_h - pt(36.0) - header_h - dock_h - footer_h - 2.0 * grid_pad_y - pt(28.0))
                .max(card_h);
        let rows_fit = ((avail_grid_h + card_gap) / (card_h + card_gap))
            .floor()
            .max(1.0) as usize;
        let max_rows = max_rows_cfg.min(rows_fit).max(1);
        let per_page = (max_rows * cols).min(max_per_page_cfg).max(1);

        *self.cols_on_screen.borrow_mut() = cols;
        *self.per_page_on_screen.borrow_mut() = per_page;
        self.clamp_page_and_selection();

        let matches_borrow = self.matches.borrow();
        let matched = &matches_borrow.as_ref().unwrap().indices;
        let selected = *self.selected.borrow();
        let page = *self.page.borrow();
        let total_pages = if matched.is_empty() {
            1
        } else {
            (matched.len() + per_page - 1) / per_page
        };
        let page_start = page * per_page;
        let page_end = (page_start + per_page).min(matched.len());
        let page_count = page_end.saturating_sub(page_start);
        let grid_rows = if page_count == 0 {
            1
        } else {
            (page_count + cols - 1) / cols
        };
        let has_pager = total_pages > 1;
        let pager_h = if has_pager { pt(28.0) } else { 0.0 };

        let grid_body_h = if page_count == 0 {
            pt(96.0)
        } else {
            grid_rows as f32 * card_h + (grid_rows.saturating_sub(1)) as f32 * card_gap
        };
        let modal_h = top_border_w
            + header_h
            + grid_pad_y
            + grid_body_h
            + pager_h
            + grid_pad_y
            + dock_h
            + footer_h;

        let mut inner_elems: Vec<ComputedElement> = Vec::new();
        let mut y = top_border_w;

        // ── 1. Header Band ────────────────────────────────────────────────
        inner_elems.push(PickerModal::compute_rect_element(
            term_window,
            &fonts.meta,
            &meta_metrics,
            border_w,
            y,
            (modal_w - 2.0 * border_w).max(0.0),
            header_h,
            100,
            ElementColors {
                border: BorderColor {
                    left: LinearRgba::TRANSPARENT,
                    right: LinearRgba::TRANSPARENT,
                    top: LinearRgba::TRANSPARENT,
                    bottom: header_border,
                },
                bg: header_bg.into(),
                text: LinearRgba::TRANSPARENT.into(),
            },
            None,
            BoxDimension {
                left: Dimension::Pixels(0.0),
                right: Dimension::Pixels(0.0),
                top: Dimension::Pixels(0.0),
                bottom: Dimension::Pixels(border_w),
            },
            None,
            None,
        )?);

        // Left: title (+ optional subtitle)
        let mut header_left_x = pad_x;
        let title_str = self.opts.title.as_deref().unwrap_or("SPACES");
        let title_y = y + ((header_h - title_line_h) / 2.0).round();
        let title_el = PickerModal::compute_text_element(
            term_window,
            &fonts.title,
            &title_metrics,
            header_left_x,
            title_y,
            pt(200.0),
            101,
            title_str.to_string(),
            header_fg,
        )?;
        header_left_x += title_el.bounds.width() + pt(12.0);
        inner_elems.push(title_el);

        if let Some(sub) = self.opts.subtitle.as_deref() {
            if !sub.is_empty() && modal_w >= pt(640.0) {
                let sub_y = y + ((header_h - meta_line_h) / 2.0).round();
                let sub_el = PickerModal::compute_text_element(
                    term_window,
                    &fonts.meta,
                    &meta_metrics,
                    header_left_x,
                    sub_y,
                    pt(220.0),
                    101,
                    truncate_with_ellipsis(sub, 34),
                    header_meta,
                )?;
                header_left_x += sub_el.bounds.width() + pt(14.0);
                inner_elems.push(sub_el);
            }
        }

        // Right: header action buttons (+ New, Reload GUI) laid out right-to-left.
        let mut header_right_x = modal_w - pad_x;
        let btn_h = (meta_line_h + pt(12.0)).max(pt(26.0));
        let btn_y = y + ((header_h - btn_h) / 2.0).round();
        for (idx, hact) in self.opts.header_actions.iter().enumerate().rev() {
            let show_hint = !filter_active && hact.hint.is_some();
            let hint_str = hact.hint.as_deref().unwrap_or("");
            let lbl_el = PickerModal::compute_text_element(
                term_window,
                &fonts.meta,
                &meta_metrics,
                0.0,
                btn_y + ((btn_h - meta_line_h) / 2.0).round(),
                pt(160.0),
                102,
                hact.label.clone(),
                rgba_or(hact.fg_color, btn_fg),
            )?;
            let lbl_w = lbl_el.bounds.width();
            let hint_box_w = if show_hint { pt(16.0) + pt(6.0) } else { 0.0 };
            let btn_w = (pt(10.0) + hint_box_w + lbl_w + pt(10.0)).round();
            let bx = header_right_x - btn_w;
            header_right_x = bx - pt(8.0);

            PickerModal::push_panel(
                &mut inner_elems,
                term_window,
                &fonts.meta,
                &meta_metrics,
                bx,
                btn_y,
                btn_w,
                btn_h,
                101,
                card_shape,
                pill_r,
                false,
                rgba_or(hact.bg_color, btn_bg),
                Some(btn_hover_bg),
                border_w,
                Some(rgba_or(hact.border_color, btn_border)),
                0.0,
                None,
                0.0,
                None,
                0.0,
                None,
                Some(UIItemType::CardGridHeaderAction(idx)),
            )?;

            let mut tx = bx + pt(10.0);
            if show_hint {
                let hb_w = pt(16.0);
                let hb_h = (meta_line_h + pt(2.0)).min(btn_h - pt(6.0));
                let hb_y = btn_y + ((btn_h - hb_h) / 2.0).round();
                PickerModal::push_panel(
                    &mut inner_elems,
                    term_window,
                    &fonts.meta,
                    &meta_metrics,
                    tx,
                    hb_y,
                    hb_w,
                    hb_h,
                    102,
                    card_shape,
                    pt(3.0),
                    false,
                    hint_bg,
                    None,
                    border_w,
                    Some(hint_border),
                    0.0,
                    None,
                    0.0,
                    None,
                    0.0,
                    None,
                    None,
                )?;
                let mut hel = PickerModal::compute_text_element(
                    term_window,
                    &fonts.meta,
                    &meta_metrics,
                    0.0,
                    hb_y + ((hb_h - meta_line_h) / 2.0).round(),
                    hb_w,
                    102,
                    hint_str.to_string(),
                    hint_fg,
                )?;
                hel.translate(euclid::vec2(
                    tx + ((hb_w - hel.bounds.width()) / 2.0).max(0.0),
                    0.0,
                ));
                inner_elems.push(hel);
                tx += hb_w + pt(6.0);
            }
            let mut lbl_el = lbl_el;
            lbl_el.translate(euclid::vec2(tx, 0.0));
            inner_elems.push(lbl_el);
        }

        // Middle: inline `/` filter input box
        let filter_x = header_left_x;
        let filter_w = (header_right_x - filter_x - pt(4.0))
            .min(pt(280.0))
            .max(pt(110.0));
        if header_right_x - header_left_x >= pt(110.0) {
            let filter_h = btn_h;
            let filter_y = btn_y;
            let filter_actual_x = (header_right_x - filter_w - pt(4.0)).max(filter_x);
            let f_border = if filter_active {
                filter_active_border
            } else {
                filter_border
            };
            PickerModal::push_panel(
                &mut inner_elems,
                term_window,
                &fonts.meta,
                &meta_metrics,
                filter_actual_x,
                filter_y,
                filter_w,
                filter_h,
                101,
                card_shape,
                pill_r,
                false,
                filter_bg,
                None,
                border_w,
                Some(f_border),
                0.0,
                None,
                0.0,
                None,
                0.0,
                None,
                Some(UIItemType::CardGridFilter),
            )?;

            let icon_sz = pt(11.0);
            let icon_x = filter_actual_x + pt(8.0);
            let icon_y = filter_y + ((filter_h - icon_sz) / 2.0).round();
            inner_elems.push(PickerModal::compute_poly_element(
                term_window,
                &fonts.meta,
                &meta_metrics,
                icon_x,
                icon_y,
                icon_sz,
                icon_sz,
                102,
                SEARCH_ICON_POLY,
                1,
                if filter_active {
                    filter_active_border
                } else {
                    placeholder_fg
                },
            )?);

            let text_x = icon_x + icon_sz + pt(6.0);
            let text_max_w = (filter_actual_x + filter_w - text_x - pt(8.0)).max(pt(24.0));
            let text_y = filter_y + ((filter_h - prompt_line_h) / 2.0).round();
            if query_str.is_empty() {
                let ph = self
                    .opts
                    .filter_placeholder
                    .as_deref()
                    .unwrap_or("/ filter...");
                let max_cols = (text_max_w / (meta_metrics.cell_size.width as f32).max(1.0))
                    .floor()
                    .max(1.0) as usize;
                inner_elems.push(PickerModal::compute_text_element(
                    term_window,
                    &fonts.meta,
                    &meta_metrics,
                    text_x,
                    filter_y + ((filter_h - meta_line_h) / 2.0).round(),
                    text_max_w,
                    102,
                    truncate_with_ellipsis(ph, max_cols),
                    placeholder_fg,
                )?);
                if filter_active {
                    let cw = match style.cursor_style.unwrap_or(PickerCursorStyle::Bar) {
                        PickerCursorStyle::Bar => pt(2.0).max(2.0),
                        PickerCursorStyle::Block => {
                            (prompt_metrics.cell_size.width as f32).max(pt(6.0))
                        }
                    };
                    inner_elems.push(PickerModal::compute_poly_element(
                        term_window,
                        &fonts.prompt,
                        &prompt_metrics,
                        text_x,
                        text_y + pt(1.0),
                        cw,
                        (prompt_line_h - pt(2.0)).max(pt(8.0)),
                        102,
                        SOLID_RECT_POLY,
                        1,
                        cursor_color,
                    )?);
                }
            } else {
                let max_cols = (text_max_w / (prompt_metrics.cell_size.width as f32).max(1.0))
                    .floor()
                    .max(1.0) as usize;
                let shown = truncate_with_ellipsis(&query_str, max_cols);
                let qel = PickerModal::compute_text_element(
                    term_window,
                    &fonts.prompt,
                    &prompt_metrics,
                    text_x,
                    text_y,
                    text_max_w,
                    102,
                    shown,
                    filter_fg,
                )?;
                let cursor_x = (text_x + qel.bounds.width() + pt(1.0))
                    .min(filter_actual_x + filter_w - pt(6.0));
                inner_elems.push(qel);
                if filter_active {
                    let cw = match style.cursor_style.unwrap_or(PickerCursorStyle::Bar) {
                        PickerCursorStyle::Bar => pt(2.0).max(2.0),
                        PickerCursorStyle::Block => {
                            (prompt_metrics.cell_size.width as f32).max(pt(6.0))
                        }
                    };
                    inner_elems.push(PickerModal::compute_poly_element(
                        term_window,
                        &fonts.prompt,
                        &prompt_metrics,
                        cursor_x,
                        text_y + pt(1.0),
                        cw,
                        (prompt_line_h - pt(2.0)).max(pt(8.0)),
                        102,
                        SOLID_RECT_POLY,
                        1,
                        cursor_color,
                    )?);
                }
            }
        }

        y += header_h + grid_pad_y;

        // ── 2. 2D Space Card Grid ─────────────────────────────────────────
        if page_count == 0 {
            let empty_msg = if self.opts.allow_empty_submit && !query_str.trim().is_empty() {
                format!("Press Enter to create \"{}\"", query_str.trim())
            } else {
                self.opts
                    .empty_text
                    .clone()
                    .unwrap_or_else(|| "No matching spaces".to_string())
            };
            let mut el = PickerModal::compute_text_element(
                term_window,
                &fonts.prompt,
                &prompt_metrics,
                0.0,
                y + ((grid_body_h - prompt_line_h) / 2.0).round(),
                content_w,
                101,
                empty_msg,
                header_meta,
            )?;
            el.translate(euclid::vec2(
                ((modal_w - el.bounds.width()) / 2.0).max(pad_x),
                0.0,
            ));
            inner_elems.push(el);
        } else {
            let card_w =
                ((content_w - (cols.saturating_sub(1)) as f32 * card_gap) / cols as f32).floor();
            let card_pad_x = pt(13.0);
            let card_pad_y = pt(11.0);
            let chip_h = (meta_line_h + pt(7.0)).max(pt(20.0));
            let chip_gap_x = pt(6.0);
            let chip_gap_y = pt(5.0);

            for slot in 0..page_count {
                let display_idx = page_start + slot;
                let card_idx = matched[display_idx];
                let card = &self.opts.cards[card_idx];
                let is_sel = display_idx == selected;

                let col = slot % cols;
                let row = slot / cols;
                let cx = pad_x + col as f32 * (card_w + card_gap);
                let cy = y + row as f32 * (card_h + card_gap);

                let c_bg = if is_sel {
                    rgba_or(card.bg_color, card_sel_bg)
                } else {
                    rgba_or(card.bg_color, card_bg)
                };
                let c_border = if is_sel {
                    card_sel_border
                } else {
                    rgba_or(card.border_color, card_border)
                };
                let c_fg = if card.dimmed && !is_sel {
                    card_dim_fg
                } else {
                    card_fg
                };

                // Push card shell at z=100 BEFORE any card button (z=101) so reverse
                // hit-testing always resolves CardGridCardAction ahead of CardGridCard.
                PickerModal::push_panel(
                    &mut inner_elems,
                    term_window,
                    &fonts.meta,
                    &meta_metrics,
                    cx,
                    cy,
                    card_w,
                    card_h,
                    100,
                    card_shape,
                    card_corner_r,
                    false,
                    c_bg,
                    Some(card_hover_bg),
                    if is_sel { pt(1.5).max(1.0) } else { border_w },
                    Some(c_border),
                    0.0,
                    None,
                    0.0,
                    None,
                    0.0,
                    None,
                    Some(UIItemType::CardGridCard(display_idx)),
                )?;

                // Optional top accent stripe on active / highlighted cards.
                if let Some(accent) = card.accent_color {
                    let inset = if card_shape == PickerShape::Rounded {
                        card_corner_r * 0.6
                    } else {
                        border_w
                    };
                    let stripe_w = (card_w - 2.0 * inset).max(0.0);
                    if stripe_w > pt(8.0) {
                        inner_elems.push(PickerModal::compute_poly_element(
                            term_window,
                            &fonts.meta,
                            &meta_metrics,
                            cx + inset,
                            cy + border_w,
                            stripe_w,
                            pt(2.0).max(2.0),
                            101,
                            SOLID_RECT_POLY,
                            1,
                            accent.to_linear(),
                        )?);
                    }
                }

                // ── Card Row 1: Hint badge + Title (left) | Meta + State pill (right) ──
                let r1_y = cy + card_pad_y;
                let mut r1_left = cx + card_pad_x;
                let mut r1_right = cx + card_w - card_pad_x;

                if let Some(st_lbl) = card.state_label.as_deref() {
                    if !st_lbl.is_empty() {
                        let st_fg = rgba_or(card.state_fg_color, card_fg);
                        let st_bg = rgba_or(card.state_bg_color, hint_bg);
                        let st_h = (meta_line_h + pt(5.0)).max(pt(18.0));
                        let st_y = r1_y + ((title_line_h - st_h) / 2.0).round();
                        let mut sel_el = PickerModal::compute_text_element(
                            term_window,
                            &fonts.meta,
                            &meta_metrics,
                            0.0,
                            st_y + ((st_h - meta_line_h) / 2.0).round(),
                            pt(90.0),
                            101,
                            st_lbl.to_string(),
                            st_fg,
                        )?;
                        let st_w = (sel_el.bounds.width() + pt(12.0)).round();
                        let sx = r1_right - st_w;
                        r1_right = sx - pt(8.0);
                        PickerModal::push_panel(
                            &mut inner_elems,
                            term_window,
                            &fonts.meta,
                            &meta_metrics,
                            sx,
                            st_y,
                            st_w,
                            st_h,
                            101,
                            card_shape,
                            pt(4.0),
                            false,
                            st_bg,
                            None,
                            0.0,
                            None,
                            0.0,
                            None,
                            0.0,
                            None,
                            0.0,
                            None,
                            None,
                        )?;
                        sel_el.translate(euclid::vec2(sx + pt(6.0), 0.0));
                        inner_elems.push(sel_el);
                    }
                }

                if let Some(meta_s) = card.meta.as_deref() {
                    if !meta_s.is_empty() {
                        let mut mel = PickerModal::compute_text_element(
                            term_window,
                            &fonts.meta,
                            &meta_metrics,
                            0.0,
                            r1_y + ((title_line_h - meta_line_h) / 2.0).round(),
                            pt(90.0),
                            101,
                            meta_s.to_string(),
                            card_meta,
                        )?;
                        let mw = mel.bounds.width();
                        if r1_right - mw > r1_left + pt(60.0) {
                            let mx = r1_right - mw;
                            r1_right = mx - pt(8.0);
                            mel.translate(euclid::vec2(mx, 0.0));
                            inner_elems.push(mel);
                        }
                    }
                }

                if !filter_active {
                    if let Some(h) = card.hint.as_deref().filter(|s| !s.is_empty()) {
                        let hb_w = pt(19.0);
                        let hb_h = (meta_line_h + pt(4.0)).max(pt(18.0));
                        let hb_y = r1_y + ((title_line_h - hb_h) / 2.0).round();
                        PickerModal::push_panel(
                            &mut inner_elems,
                            term_window,
                            &fonts.meta,
                            &meta_metrics,
                            r1_left,
                            hb_y,
                            hb_w,
                            hb_h,
                            101,
                            card_shape,
                            pt(4.0),
                            false,
                            hint_bg,
                            None,
                            border_w,
                            Some(hint_border),
                            0.0,
                            None,
                            0.0,
                            None,
                            0.0,
                            None,
                            None,
                        )?;
                        let mut hel = PickerModal::compute_text_element(
                            term_window,
                            &fonts.meta,
                            &meta_metrics,
                            0.0,
                            hb_y + ((hb_h - meta_line_h) / 2.0).round(),
                            hb_w,
                            101,
                            h.to_string(),
                            hint_fg,
                        )?;
                        hel.translate(euclid::vec2(
                            r1_left + ((hb_w - hel.bounds.width()) / 2.0).max(0.0),
                            0.0,
                        ));
                        inner_elems.push(hel);
                        r1_left += hb_w + pt(8.0);
                    }
                }

                let title_avail = (r1_right - r1_left).max(pt(30.0));
                let title_cols = (title_avail / (title_metrics.cell_size.width as f32).max(1.0))
                    .floor()
                    .max(1.0) as usize;
                inner_elems.push(PickerModal::compute_text_element(
                    term_window,
                    &fonts.title,
                    &title_metrics,
                    r1_left,
                    r1_y,
                    title_avail,
                    101,
                    truncate_with_ellipsis(&card.title, title_cols),
                    c_fg,
                )?);

                // ── Card Row 2: Wrapped miniature folder chips (max 2 rows) ──
                let mut chips_top = r1_y + title_line_h + pt(9.0);
                if let Some(sub) = card.subtitle.as_deref().filter(|s| !s.is_empty()) {
                    let sub_avail = (card_w - 2.0 * card_pad_x).max(pt(40.0));
                    let sub_cols = (sub_avail / (meta_metrics.cell_size.width as f32).max(1.0))
                        .floor()
                        .max(1.0) as usize;
                    inner_elems.push(PickerModal::compute_text_element(
                        term_window,
                        &fonts.meta,
                        &meta_metrics,
                        cx + card_pad_x,
                        r1_y + title_line_h + pt(2.0),
                        sub_avail,
                        101,
                        truncate_with_ellipsis(sub, sub_cols),
                        card_meta,
                    )?);
                    chips_top = r1_y + title_line_h + meta_line_h + pt(6.0);
                }

                let card_footer_h = (meta_line_h + pt(10.0)).max(pt(24.0));
                let card_footer_y = cy + card_h - card_pad_y - card_footer_h;
                let chips_max_y = card_footer_y - pt(6.0);

                let chip_left_edge = cx + card_pad_x;
                let chip_right_edge = cx + card_w - card_pad_x;
                let mut chip_x = chip_left_edge;
                let mut chip_y = chips_top;
                let mut chip_row = 0usize;

                let overflow_reserve = card.chips_overflow.as_deref().map_or(0.0, |ov| {
                    (ov.len() as f32) * (meta_metrics.cell_size.width as f32) + pt(16.0)
                });

                for (ci, chip) in card.chips.iter().enumerate() {
                    if chip_y + chip_h > chips_max_y || chip_row >= 2 {
                        break;
                    }
                    let has_dot = chip.dot_color.is_some();
                    let dot_sz = pt(5.5).max(4.0);
                    let dot_space = if has_dot { dot_sz + pt(5.0) } else { 0.0 };

                    let max_chip_label_cols = 18usize;
                    let lbl_text = truncate_with_ellipsis(&chip.label, max_chip_label_cols);
                    let lbl_el = PickerModal::compute_text_element(
                        term_window,
                        &fonts.meta,
                        &meta_metrics,
                        0.0,
                        chip_y + ((chip_h - meta_line_h) / 2.0).round(),
                        chip_right_edge - chip_left_edge,
                        101,
                        lbl_text,
                        rgba_or(chip.fg_color, chip_fg),
                    )?;
                    let accent_el = match chip.accent.as_deref().filter(|s| !s.is_empty()) {
                        Some(acc) => Some(PickerModal::compute_text_element(
                            term_window,
                            &fonts.meta,
                            &meta_metrics,
                            0.0,
                            chip_y + ((chip_h - meta_line_h) / 2.0).round(),
                            pt(40.0),
                            101,
                            acc.to_string(),
                            rgba_or(chip.accent_color, card_sel_border),
                        )?),
                        None => None,
                    };
                    let acc_w = accent_el
                        .as_ref()
                        .map_or(0.0, |e| e.bounds.width() + pt(4.0));
                    let chip_w = (pt(7.0) + dot_space + lbl_el.bounds.width() + acc_w + pt(7.0))
                        .min(chip_right_edge - chip_left_edge)
                        .round();

                    let is_last_chip = ci + 1 == card.chips.len();
                    let row_limit = if chip_row == 1 && !is_last_chip {
                        chip_right_edge - overflow_reserve
                    } else {
                        chip_right_edge
                    };

                    if chip_x > chip_left_edge && chip_x + chip_w > row_limit {
                        chip_row += 1;
                        chip_x = chip_left_edge;
                        chip_y += chip_h + chip_gap_y;
                        if chip_y + chip_h > chips_max_y || chip_row >= 2 {
                            break;
                        }
                    }

                    PickerModal::push_panel(
                        &mut inner_elems,
                        term_window,
                        &fonts.meta,
                        &meta_metrics,
                        chip_x,
                        chip_y,
                        chip_w,
                        chip_h,
                        101,
                        card_shape,
                        pt(4.0),
                        false,
                        rgba_or(chip.bg_color, chip_bg),
                        None,
                        border_w,
                        Some(rgba_or(chip.border_color, chip_border)),
                        0.0,
                        None,
                        0.0,
                        None,
                        0.0,
                        None,
                        None,
                    )?;

                    let mut inner_x = chip_x + pt(7.0);
                    if let Some(dcol) = chip.dot_color {
                        inner_elems.push(PickerModal::compute_poly_element(
                            term_window,
                            &fonts.meta,
                            &meta_metrics,
                            inner_x,
                            chip_y + ((chip_h - dot_sz) / 2.0).round(),
                            dot_sz,
                            dot_sz,
                            101,
                            DOT_POLY,
                            1,
                            dcol.to_linear(),
                        )?);
                        inner_x += dot_space;
                    }
                    let mut lbl_el = lbl_el;
                    let text_dy =
                        chip_y + ((chip_h - meta_line_h) / 2.0).round() - lbl_el.bounds.min_y();
                    lbl_el.translate(euclid::vec2(inner_x, text_dy));
                    let lbl_w = lbl_el.bounds.width();
                    inner_elems.push(lbl_el);
                    if let Some(mut ael) = accent_el {
                        let ady =
                            chip_y + ((chip_h - meta_line_h) / 2.0).round() - ael.bounds.min_y();
                        ael.translate(euclid::vec2(inner_x + lbl_w + pt(4.0), ady));
                        inner_elems.push(ael);
                    }

                    chip_x += chip_w + chip_gap_x;
                }

                if let Some(ov) = card.chips_overflow.as_deref().filter(|s| !s.is_empty()) {
                    if chip_y + chip_h <= chips_max_y {
                        let mut oel = PickerModal::compute_text_element(
                            term_window,
                            &fonts.meta,
                            &meta_metrics,
                            0.0,
                            chip_y + ((chip_h - meta_line_h) / 2.0).round(),
                            pt(48.0),
                            101,
                            ov.to_string(),
                            card_meta,
                        )?;
                        let ow = oel.bounds.width();
                        if chip_x + ow <= chip_right_edge {
                            oel.translate(euclid::vec2(chip_x + pt(2.0), 0.0));
                            inner_elems.push(oel);
                        }
                    }
                }

                // ── Card Row 3: Attention footer (left) | Park button (right, z=101) ──
                let mut footer_right_limit = cx + card_w - card_pad_x;
                if let (Some(albl), Some(_aid)) = (
                    card.action_label.as_deref().filter(|s| !s.is_empty()),
                    card.action_id.as_deref(),
                ) {
                    let show_ahint =
                        !filter_active && is_sel && card.action_hint.as_deref().is_some();
                    let label_text = if show_ahint {
                        format!("[{}] {}", card.action_hint.as_deref().unwrap_or(""), albl)
                    } else {
                        albl.to_string()
                    };
                    let ab_h = (meta_line_h + pt(8.0)).max(pt(22.0));
                    let ab_y = card_footer_y + ((card_footer_h - ab_h) / 2.0).round();
                    let mut ael = PickerModal::compute_text_element(
                        term_window,
                        &fonts.meta,
                        &meta_metrics,
                        0.0,
                        ab_y + ((ab_h - meta_line_h) / 2.0).round(),
                        pt(110.0),
                        102,
                        label_text,
                        btn_fg,
                    )?;
                    let ab_w = (ael.bounds.width() + pt(16.0)).round();
                    let ab_x = footer_right_limit - ab_w;
                    footer_right_limit = ab_x - pt(8.0);

                    // z=101 button pushed AFTER z=100 card shell -> wins reverse hit-test.
                    PickerModal::push_panel(
                        &mut inner_elems,
                        term_window,
                        &fonts.meta,
                        &meta_metrics,
                        ab_x,
                        ab_y,
                        ab_w,
                        ab_h,
                        101,
                        card_shape,
                        pill_r,
                        false,
                        btn_bg,
                        Some(btn_hover_bg),
                        border_w,
                        Some(btn_border),
                        0.0,
                        None,
                        0.0,
                        None,
                        0.0,
                        None,
                        Some(UIItemType::CardGridCardAction(display_idx)),
                    )?;
                    ael.translate(euclid::vec2(ab_x + pt(8.0), 0.0));
                    inner_elems.push(ael);
                }

                if let Some(foot) = card.footer.as_deref().filter(|s| !s.is_empty()) {
                    let favail = (footer_right_limit - (cx + card_pad_x)).max(pt(24.0));
                    let fcols = (favail / (meta_metrics.cell_size.width as f32).max(1.0))
                        .floor()
                        .max(1.0) as usize;
                    inner_elems.push(PickerModal::compute_text_element(
                        term_window,
                        &fonts.meta,
                        &meta_metrics,
                        cx + card_pad_x,
                        card_footer_y + ((card_footer_h - meta_line_h) / 2.0).round(),
                        favail,
                        101,
                        truncate_with_ellipsis(foot, fcols),
                        rgba_or(card.footer_color, card_meta),
                    )?);
                }
            }
        }

        y += grid_body_h;

        // ── 2b. Pagination Strip (only when total_pages > 1) ──────────────
        if has_pager {
            let py = y + pt(6.0);
            let nav_h = (meta_line_h + pt(6.0)).max(pt(20.0));
            let label = format!("Page {} / {}", page + 1, total_pages);
            let mut lel = PickerModal::compute_text_element(
                term_window,
                &fonts.meta,
                &meta_metrics,
                0.0,
                py + ((nav_h - meta_line_h) / 2.0).round(),
                pt(120.0),
                101,
                label,
                header_meta,
            )?;
            let lw = lel.bounds.width();
            let lx = ((modal_w - lw) / 2.0).round();
            lel.translate(euclid::vec2(lx, 0.0));
            inner_elems.push(lel);

            // Prev button
            let prev_w = pt(56.0);
            let prev_x = lx - prev_w - pt(12.0);
            PickerModal::push_panel(
                &mut inner_elems,
                term_window,
                &fonts.meta,
                &meta_metrics,
                prev_x,
                py,
                prev_w,
                nav_h,
                101,
                card_shape,
                pill_r,
                false,
                btn_bg,
                Some(btn_hover_bg),
                border_w,
                Some(btn_border),
                0.0,
                None,
                0.0,
                None,
                0.0,
                None,
                Some(UIItemType::CardGridPageNav(-1)),
            )?;
            let mut pel = PickerModal::compute_text_element(
                term_window,
                &fonts.meta,
                &meta_metrics,
                0.0,
                py + ((nav_h - meta_line_h) / 2.0).round(),
                prev_w,
                102,
                "[ Prev".to_string(),
                if page > 0 { btn_fg } else { header_meta },
            )?;
            pel.translate(euclid::vec2(
                prev_x + ((prev_w - pel.bounds.width()) / 2.0).max(0.0),
                0.0,
            ));
            inner_elems.push(pel);

            // Next button
            let next_w = pt(56.0);
            let next_x = lx + lw + pt(12.0);
            PickerModal::push_panel(
                &mut inner_elems,
                term_window,
                &fonts.meta,
                &meta_metrics,
                next_x,
                py,
                next_w,
                nav_h,
                101,
                card_shape,
                pill_r,
                false,
                btn_bg,
                Some(btn_hover_bg),
                border_w,
                Some(btn_border),
                0.0,
                None,
                0.0,
                None,
                0.0,
                None,
                Some(UIItemType::CardGridPageNav(1)),
            )?;
            let mut nel = PickerModal::compute_text_element(
                term_window,
                &fonts.meta,
                &meta_metrics,
                0.0,
                py + ((nav_h - meta_line_h) / 2.0).round(),
                next_w,
                102,
                "Next ]".to_string(),
                if page + 1 < total_pages {
                    btn_fg
                } else {
                    header_meta
                },
            )?;
            nel.translate(euclid::vec2(
                next_x + ((next_w - nel.bounds.width()) / 2.0).max(0.0),
                0.0,
            ));
            inner_elems.push(nel);

            y += pager_h;
        }

        y += grid_pad_y;

        // ── 3. Remote Machines Dock ───────────────────────────────────────
        if has_dock {
            inner_elems.push(PickerModal::compute_rect_element(
                term_window,
                &fonts.meta,
                &meta_metrics,
                border_w,
                y,
                (modal_w - 2.0 * border_w).max(0.0),
                dock_h,
                100,
                ElementColors {
                    border: BorderColor {
                        left: LinearRgba::TRANSPARENT,
                        right: LinearRgba::TRANSPARENT,
                        top: dock_border,
                        bottom: LinearRgba::TRANSPARENT,
                    },
                    bg: dock_bg.into(),
                    text: LinearRgba::TRANSPARENT.into(),
                },
                None,
                BoxDimension {
                    left: Dimension::Pixels(0.0),
                    right: Dimension::Pixels(0.0),
                    top: Dimension::Pixels(border_w),
                    bottom: Dimension::Pixels(0.0),
                },
                None,
                None,
            )?);

            let mut dock_x = pad_x;
            if let Some(dtitle) = self.opts.dock_title.as_deref().filter(|s| !s.is_empty()) {
                let dt_el = PickerModal::compute_text_element(
                    term_window,
                    &fonts.meta,
                    &meta_metrics,
                    dock_x,
                    y + ((dock_h - meta_line_h) / 2.0).round(),
                    pt(140.0),
                    101,
                    dtitle.to_string(),
                    dock_meta,
                )?;
                dock_x += dt_el.bounds.width() + pt(14.0);
                inner_elems.push(dt_el);
            }

            let dock_avail = (modal_w - pad_x - dock_x).max(pt(120.0));
            let dock_gap = pt(10.0);
            let n_dock = self.opts.dock_items.len();
            let item_w = ((dock_avail - (n_dock.saturating_sub(1)) as f32 * dock_gap)
                / n_dock as f32)
                .min(pt(300.0))
                .max(pt(120.0))
                .floor();
            let item_h = (dock_h - pt(20.0)).max(pt(42.0));
            let item_y = y + ((dock_h - item_h) / 2.0).round();

            for (i, ditem) in self.opts.dock_items.iter().enumerate() {
                let ix = dock_x + i as f32 * (item_w + dock_gap);
                if ix + item_w > modal_w - pad_x + 2.0 {
                    break;
                }
                PickerModal::push_panel(
                    &mut inner_elems,
                    term_window,
                    &fonts.meta,
                    &meta_metrics,
                    ix,
                    item_y,
                    item_w,
                    item_h,
                    101,
                    card_shape,
                    pill_r,
                    false,
                    dock_item_bg,
                    Some(dock_item_hover_bg),
                    border_w,
                    Some(dock_item_border),
                    0.0,
                    None,
                    0.0,
                    None,
                    0.0,
                    None,
                    Some(UIItemType::CardGridDockItem(i)),
                )?;

                let mut lx = ix + pt(10.0);
                let top_line_y = item_y + pt(7.0);
                if !filter_active {
                    if let Some(h) = ditem.hint.as_deref().filter(|s| !s.is_empty()) {
                        let hb_w = pt(17.0);
                        let hb_h = (meta_line_h + pt(2.0)).max(pt(16.0));
                        let hb_y = top_line_y + ((title_line_h - hb_h) / 2.0).round();
                        PickerModal::push_panel(
                            &mut inner_elems,
                            term_window,
                            &fonts.meta,
                            &meta_metrics,
                            lx,
                            hb_y,
                            hb_w,
                            hb_h,
                            102,
                            card_shape,
                            pt(3.0),
                            false,
                            hint_bg,
                            None,
                            border_w,
                            Some(hint_border),
                            0.0,
                            None,
                            0.0,
                            None,
                            0.0,
                            None,
                            None,
                        )?;
                        let mut hel = PickerModal::compute_text_element(
                            term_window,
                            &fonts.meta,
                            &meta_metrics,
                            0.0,
                            hb_y + ((hb_h - meta_line_h) / 2.0).round(),
                            hb_w,
                            102,
                            h.to_string(),
                            hint_fg,
                        )?;
                        hel.translate(euclid::vec2(
                            lx + ((hb_w - hel.bounds.width()) / 2.0).max(0.0),
                            0.0,
                        ));
                        inner_elems.push(hel);
                        lx += hb_w + pt(7.0);
                    }
                }

                // Right status label (RUNNING / OFFLINE)
                let mut rx = ix + item_w - pt(10.0);
                if let Some(st) = ditem.status_label.as_deref().filter(|s| !s.is_empty()) {
                    let mut sel = PickerModal::compute_text_element(
                        term_window,
                        &fonts.meta,
                        &meta_metrics,
                        0.0,
                        top_line_y + ((title_line_h - meta_line_h) / 2.0).round(),
                        pt(80.0),
                        102,
                        st.to_string(),
                        rgba_or(ditem.status_color, dock_meta),
                    )?;
                    let sw = sel.bounds.width();
                    rx -= sw;
                    sel.translate(euclid::vec2(rx, 0.0));
                    inner_elems.push(sel);
                    rx -= pt(6.0);
                }

                let name_fg = if ditem.dimmed { card_dim_fg } else { dock_fg };
                let name_avail = (rx - lx).max(pt(24.0));
                let name_cols = (name_avail / (title_metrics.cell_size.width as f32).max(1.0))
                    .floor()
                    .max(1.0) as usize;
                inner_elems.push(PickerModal::compute_text_element(
                    term_window,
                    &fonts.title,
                    &title_metrics,
                    lx,
                    top_line_y,
                    name_avail,
                    102,
                    truncate_with_ellipsis(&ditem.title, name_cols),
                    name_fg,
                )?);

                // Second line inside dock item: meta/subtitle left, attention footer right
                let bot_y = item_y + item_h - meta_line_h - pt(6.0);
                let left_sub = ditem
                    .meta
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .or(ditem.subtitle.as_deref());
                let mut bot_rx = ix + item_w - pt(10.0);
                if let Some(df) = ditem.footer.as_deref().filter(|s| !s.is_empty()) {
                    let mut fel = PickerModal::compute_text_element(
                        term_window,
                        &fonts.meta,
                        &meta_metrics,
                        0.0,
                        bot_y,
                        pt(110.0),
                        102,
                        df.to_string(),
                        rgba_or(ditem.footer_color, dock_meta),
                    )?;
                    bot_rx -= fel.bounds.width();
                    fel.translate(euclid::vec2(bot_rx, 0.0));
                    inner_elems.push(fel);
                    bot_rx -= pt(6.0);
                }
                if let Some(ls) = left_sub.filter(|s| !s.is_empty()) {
                    let sub_avail = (bot_rx - lx).max(pt(20.0));
                    let sub_cols = (sub_avail / (meta_metrics.cell_size.width as f32).max(1.0))
                        .floor()
                        .max(1.0) as usize;
                    inner_elems.push(PickerModal::compute_text_element(
                        term_window,
                        &fonts.meta,
                        &meta_metrics,
                        lx,
                        bot_y,
                        sub_avail,
                        102,
                        truncate_with_ellipsis(ls, sub_cols),
                        dock_meta,
                    )?);
                }
            }

            y += dock_h;
        }

        // ── 4. Footer Hint Strip ──────────────────────────────────────────
        if has_footer {
            inner_elems.push(PickerModal::compute_rect_element(
                term_window,
                &fonts.meta,
                &meta_metrics,
                border_w,
                y,
                (modal_w - 2.0 * border_w).max(0.0),
                (footer_h - border_w).max(0.0),
                100,
                ElementColors {
                    border: BorderColor {
                        left: LinearRgba::TRANSPARENT,
                        right: LinearRgba::TRANSPARENT,
                        top: footer_border,
                        bottom: LinearRgba::TRANSPARENT,
                    },
                    bg: footer_bg.into(),
                    text: LinearRgba::TRANSPARENT.into(),
                },
                None,
                BoxDimension {
                    left: Dimension::Pixels(0.0),
                    right: Dimension::Pixels(0.0),
                    top: Dimension::Pixels(border_w),
                    bottom: Dimension::Pixels(0.0),
                },
                None,
                None,
            )?);

            let fy = y + ((footer_h - meta_line_h) / 2.0).round();
            let mut fx = pad_x;
            for hint in &self.opts.footer_left {
                let ktxt = if style.footer_bracket_keys {
                    format!("[{}]", hint.key)
                } else {
                    hint.key.clone()
                };
                let kel = PickerModal::compute_text_element(
                    term_window,
                    &fonts.meta,
                    &meta_metrics,
                    fx,
                    fy,
                    pt(120.0),
                    101,
                    ktxt,
                    rgba_or(hint.key_color, footer_key),
                )?;
                fx += kel.bounds.width() + pt(4.0);
                inner_elems.push(kel);
                let lel = PickerModal::compute_text_element(
                    term_window,
                    &fonts.meta,
                    &meta_metrics,
                    fx,
                    fy,
                    pt(140.0),
                    101,
                    hint.label.clone(),
                    rgba_or(hint.color, footer_fg),
                )?;
                fx += lel.bounds.width() + pt(12.0);
                inner_elems.push(lel);
            }

            let mut frx = modal_w - pad_x;
            for hint in self.opts.footer_right.iter().rev() {
                let mut lel = PickerModal::compute_text_element(
                    term_window,
                    &fonts.meta,
                    &meta_metrics,
                    0.0,
                    fy,
                    pt(140.0),
                    101,
                    hint.label.clone(),
                    rgba_or(hint.color, footer_fg),
                )?;
                frx -= lel.bounds.width();
                lel.translate(euclid::vec2(frx, 0.0));
                inner_elems.push(lel);
                frx -= pt(4.0);

                let ktxt = if style.footer_bracket_keys {
                    format!("[{}]", hint.key)
                } else {
                    hint.key.clone()
                };
                let mut kel = PickerModal::compute_text_element(
                    term_window,
                    &fonts.meta,
                    &meta_metrics,
                    0.0,
                    fy,
                    pt(120.0),
                    101,
                    ktxt,
                    rgba_or(hint.key_color, footer_key),
                )?;
                frx -= kel.bounds.width();
                kel.translate(euclid::vec2(frx, 0.0));
                inner_elems.push(kel);
                frx -= pt(12.0);
            }
        }

        // ── Assemble layers: Scrim (98) -> Modal shell (99) -> Inner (100/101/102) ──
        let modal_x = ((win_w - modal_w) / 2.0).round().max(pt(8.0));
        let modal_y = (pane_top + ((pane_h - modal_h) * 0.42).max(pt(12.0)))
            .min((pane_bottom - modal_h - pt(10.0)).max(pane_top + pt(6.0)))
            .round();

        let mut out: Vec<ComputedElement> = Vec::with_capacity(inner_elems.len() + 4);

        // Layer 0: Scrim over panes (leaves tab bar uncovered and clickable).
        out.push(PickerModal::compute_rect_element(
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
            Some(UIItemType::CardGridScrim),
        )?);

        // Layer 1: Outer container shell.
        PickerModal::push_panel(
            &mut out,
            term_window,
            &fonts.meta,
            &meta_metrics,
            modal_x,
            modal_y,
            modal_w,
            modal_h,
            99,
            shape,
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
            Some(UIItemType::CardGridModal),
        )?;

        let shift = euclid::vec2(modal_x, modal_y);
        for mut el in inner_elems {
            el.translate(shift);
            out.push(el);
        }

        Ok(out)
    }
}

impl Modal for CardGridModal {
    fn perform_assignment(&self, assignment: &KeyAssignment, term_window: &mut TermWindow) -> bool {
        match assignment {
            KeyAssignment::PasteFrom(source) => {
                if let Some(window) = term_window.window.clone() {
                    let clip_kind = match source {
                        ClipboardPasteSource::Clipboard => ::window::Clipboard::Clipboard,
                        ClipboardPasteSource::PrimarySelection => {
                            ::window::Clipboard::PrimarySelection
                        }
                    };
                    let future = window.get_clipboard(clip_kind);
                    promise::spawn::spawn(async move {
                        if let Ok(clip) = future.await {
                            window.notify(crate::termwindow::TermWindowNotif::Apply(Box::new(
                                move |tw| {
                                    if let Some(modal) = tw.get_modal() {
                                        if let Some(grid) = modal.downcast_ref::<CardGridModal>() {
                                            grid.paste_text(&clip, tw);
                                        }
                                    }
                                },
                            )));
                        }
                    })
                    .detach();
                }
                true
            }
            KeyAssignment::QuitApplication
            | KeyAssignment::Hide
            | KeyAssignment::HideApplication
            | KeyAssignment::ToggleFullScreen
            | KeyAssignment::ReloadConfiguration
            | KeyAssignment::SwitchToWorkspace { .. } => false,
            _ => true,
        }
    }

    fn mouse_event(&self, _event: MouseEvent, _term_window: &mut TermWindow) -> anyhow::Result<()> {
        Ok(())
    }

    fn composed_text(&self, text: &str, term_window: &mut TermWindow) -> bool {
        if *self.filter_active.borrow() {
            let clean = sanitize_paste_text(text);
            if !clean.is_empty() {
                self.query.borrow_mut().push_str(&clean);
                self.ensure_matches();
                term_window.invalidate_modal();
            }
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
        match self.handle_key_pure(key, mods) {
            KeyOutcome::Unhandled => Ok(false),
            KeyOutcome::Ignored => Ok(true),
            KeyOutcome::Redraw => {
                term_window.invalidate_modal();
                Ok(true)
            }
            KeyOutcome::Close => {
                term_window.cancel_modal();
                Ok(true)
            }
            KeyOutcome::Emit { result, keep_open } => {
                self.dispatch_result(result, keep_open, term_window);
                Ok(true)
            }
        }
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

    fn reconfigure(&self, _term_window: &mut TermWindow) {
        self.element.borrow_mut().take();
        self.fonts.borrow_mut().take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_card(id: &str, title: &str, hint: Option<&str>) -> CardGridCard {
        CardGridCard {
            id: id.to_string(),
            title: title.to_string(),
            hint: hint.map(str::to_string),
            ..Default::default()
        }
    }

    fn sample_opts(cards: Vec<CardGridCard>) -> CardGridOptions {
        CardGridOptions {
            action: KeyAssignment::EmitEvent("test-card-grid".to_string()),
            title: Some("SPACES".to_string()),
            subtitle: None,
            filter_placeholder: None,
            empty_text: None,
            initial_query: None,
            initial_filter_active: false,
            initial_selected_id: None,
            allow_empty_submit: true,
            dock_title: Some("REMOTE".to_string()),
            cards,
            header_actions: vec![
                CardGridHeaderAction {
                    id: "new_space".to_string(),
                    label: "+ New".to_string(),
                    hint: Some("n".to_string()),
                    keep_open: true,
                    ..Default::default()
                },
                CardGridHeaderAction {
                    id: "reload_gui".to_string(),
                    label: "Reload GUI".to_string(),
                    hint: Some("r".to_string()),
                    keep_open: false,
                    ..Default::default()
                },
            ],
            dock_items: vec![
                CardGridDockItem {
                    id: "machine:work".to_string(),
                    title: "Work".to_string(),
                    hint: Some("1".to_string()),
                    ..Default::default()
                },
                CardGridDockItem {
                    id: "machine:mini".to_string(),
                    title: "Mini".to_string(),
                    hint: Some("2".to_string()),
                    ..Default::default()
                },
            ],
            keys: vec![],
            footer_left: vec![],
            footer_right: vec![],
            style: CardGridStyle {
                max_cards_per_page: Some(6),
                columns: Some(3),
                ..Default::default()
            },
        }
    }

    #[test]
    fn rejects_non_callback_action() {
        let mut opts = sample_opts(vec![]);
        opts.action = KeyAssignment::Nop;
        assert!(CardGridModal::new(opts).is_err());
    }

    #[test]
    fn hint_mode_dispatches_cards_actions_header_and_dock() {
        let mut c0 = sample_card("ws:default", "default", None);
        c0.action_id = Some("park".to_string());
        c0.action_label = Some("Park".to_string());
        c0.action_hint = Some("p".to_string());
        c0.action_keep_open = false;

        let mut c1 = sample_card("ws:gbg", "glass-bead-game", Some("a"));
        c1.action_id = Some("park".to_string());
        c1.action_label = Some("Park".to_string());
        c1.action_hint = Some("p".to_string());
        c1.action_keep_open = true;

        let modal = CardGridModal::new(sample_opts(vec![c0, c1])).unwrap();

        // Card hint 'a' fires card 1 immediately.
        assert_eq!(
            modal.handle_key_pure(KeyCode::Char('a'), KeyModifiers::NONE),
            KeyOutcome::Emit {
                result: CardGridResult {
                    kind: "card".to_string(),
                    id: Some("ws:gbg".to_string()),
                    action_id: None,
                    query: String::new(),
                    index: Some(2),
                },
                keep_open: false,
            }
        );

        // Selected card action hint 'p' fires card_action on card 0.
        assert_eq!(
            modal.handle_key_pure(KeyCode::Char('p'), KeyModifiers::NONE),
            KeyOutcome::Emit {
                result: CardGridResult {
                    kind: "card_action".to_string(),
                    id: Some("ws:default".to_string()),
                    action_id: Some("park".to_string()),
                    query: String::new(),
                    index: Some(1),
                },
                keep_open: false,
            }
        );

        // Header action hint 'n' fires keep_open header_action.
        assert_eq!(
            modal.handle_key_pure(KeyCode::Char('n'), KeyModifiers::NONE),
            KeyOutcome::Emit {
                result: CardGridResult {
                    kind: "header_action".to_string(),
                    id: Some("new_space".to_string()),
                    action_id: None,
                    query: String::new(),
                    index: Some(1),
                },
                keep_open: true,
            }
        );

        // Dock hint '1' fires dock_item.
        assert_eq!(
            modal.handle_key_pure(KeyCode::Char('1'), KeyModifiers::NONE),
            KeyOutcome::Emit {
                result: CardGridResult {
                    kind: "dock_item".to_string(),
                    id: Some("machine:work".to_string()),
                    action_id: None,
                    query: String::new(),
                    index: Some(1),
                },
                keep_open: false,
            }
        );

        // Unmatched printable character in hint mode is ignored and does not mutate query.
        assert_eq!(
            modal.handle_key_pure(KeyCode::Char('z'), KeyModifiers::NONE),
            KeyOutcome::Ignored
        );
        assert!(modal.query.borrow().is_empty());
    }

    #[test]
    fn slash_enters_filter_mode_suppressing_hints_and_esc_pops_back_before_closing() {
        let modal = CardGridModal::new(sample_opts(vec![
            sample_card("ws:default", "default", None),
            sample_card("ws:gbg", "glass-bead-game", Some("a")),
        ]))
        .unwrap();

        assert!(!*modal.filter_active.borrow());
        assert_eq!(
            modal.handle_key_pure(KeyCode::Char('/'), KeyModifiers::NONE),
            KeyOutcome::Redraw
        );
        assert!(*modal.filter_active.borrow());

        // Hint keys ('a', '1', 'n', '/') append to query instead of firing hints.
        for ch in ['a', '1', 'n', '/'] {
            assert_eq!(
                modal.handle_key_pure(KeyCode::Char(ch), KeyModifiers::NONE),
                KeyOutcome::Redraw
            );
        }
        assert_eq!(*modal.query.borrow(), "a1n/");

        // First Esc clears filter and returns to hint mode without closing.
        assert_eq!(
            modal.handle_key_pure(KeyCode::Escape, KeyModifiers::NONE),
            KeyOutcome::Redraw
        );
        assert!(!*modal.filter_active.borrow());
        assert!(modal.query.borrow().is_empty());

        // Second Esc in hint mode closes the modal.
        assert_eq!(
            modal.handle_key_pure(KeyCode::Escape, KeyModifiers::NONE),
            KeyOutcome::Close
        );
    }

    #[test]
    fn filter_matches_title_chips_and_search_text_and_allows_empty_submit() {
        let mut c0 = sample_card("ws:default", "default", None);
        c0.chips.push(CardGridChip {
            label: "bootstrap 4".to_string(),
            ..Default::default()
        });
        let mut c1 = sample_card("ws:gbg", "glass-bead-game", Some("a"));
        c1.search_text = Some("castalia philosophy".to_string());

        let modal = CardGridModal::new(sample_opts(vec![c0, c1])).unwrap();
        modal.handle_key_pure(KeyCode::Char('/'), KeyModifiers::NONE);

        // Match via chip label
        for ch in "boot".chars() {
            modal.handle_key_pure(KeyCode::Char(ch), KeyModifiers::NONE);
        }
        assert_eq!(modal.matches.borrow().as_ref().unwrap().indices, vec![0]);

        // Clear and match via search_text
        modal.handle_key_pure(KeyCode::Char('u'), KeyModifiers::CTRL);
        for ch in "castalia".chars() {
            modal.handle_key_pure(KeyCode::Char(ch), KeyModifiers::NONE);
        }
        assert_eq!(modal.matches.borrow().as_ref().unwrap().indices, vec![1]);

        // Non-matching query submits as empty_submit when allow_empty_submit = true.
        modal.handle_key_pure(KeyCode::Char('u'), KeyModifiers::CTRL);
        for ch in "new-space".chars() {
            modal.handle_key_pure(KeyCode::Char(ch), KeyModifiers::NONE);
        }
        assert!(modal.matches.borrow().as_ref().unwrap().indices.is_empty());
        assert_eq!(
            modal.handle_key_pure(KeyCode::Enter, KeyModifiers::NONE),
            KeyOutcome::Emit {
                result: CardGridResult {
                    kind: "empty_submit".to_string(),
                    id: None,
                    action_id: None,
                    query: "new-space".to_string(),
                    index: None,
                },
                keep_open: false,
            }
        );
    }

    #[test]
    fn pagination_and_2d_navigation_clamp_across_pages() {
        let cards: Vec<CardGridCard> = (0..8)
            .map(|i| sample_card(&format!("c{i}"), &format!("space-{i}"), None))
            .collect();
        let modal = CardGridModal::new(sample_opts(cards)).unwrap();

        assert_eq!(*modal.page.borrow(), 0);
        assert_eq!(*modal.selected.borrow(), 0);

        // Down moves by 3 columns: 0 -> 3.
        assert_eq!(
            modal.handle_key_pure(KeyCode::DownArrow, KeyModifiers::NONE),
            KeyOutcome::Redraw
        );
        assert_eq!(*modal.selected.borrow(), 3);
        assert_eq!(*modal.page.borrow(), 0);

        // PageDown / ']' moves to page 1 (cards 6..8) and clamps selected to 7.
        assert_eq!(
            modal.handle_key_pure(KeyCode::Char(']'), KeyModifiers::NONE),
            KeyOutcome::Redraw
        );
        assert_eq!(*modal.page.borrow(), 1);
        assert_eq!(*modal.selected.borrow(), 7);

        // Next page at end is ignored.
        assert_eq!(
            modal.handle_key_pure(KeyCode::PageDown, KeyModifiers::NONE),
            KeyOutcome::Ignored
        );

        // '[' returns to page 0.
        assert_eq!(
            modal.handle_key_pure(KeyCode::Char('['), KeyModifiers::NONE),
            KeyOutcome::Redraw
        );
        assert_eq!(*modal.page.borrow(), 0);
        assert_eq!(*modal.selected.borrow(), 1);
    }

    #[test]
    fn paste_activates_filter_mode_and_sanitizes() {
        let modal =
            CardGridModal::new(sample_opts(vec![sample_card("c0", "default", None)])).unwrap();
        assert!(!*modal.filter_active.borrow());
        assert!(modal.paste_text_pure("  my-space\nsecond line\x07"));
        assert!(*modal.filter_active.borrow());
        assert_eq!(*modal.query.borrow(), "my-space");
    }
}
