//! Immutable visible content for a renderer that has no live terminal,
//! window or scripting context.
use super::command_drawer::{covers_earlier, is_raised};
use super::shadertoy::ShadertoyInputs;
use super::webgpu::Effect;
use super::{RenderContext, TermWindow, WebGpuState, ATLAS_SIZE};
use crate::engine_protocol::Extent;
use crate::renderstate::RenderState;
use crate::selection::{Selection, SelectionRange};
use crate::tabbar::TabBarState;
use crate::utilsprites::RenderMetrics;
use anyhow::{bail, ensure, Context};
use config::{Config, ConfigHandle};
use mux::domain::DomainId;
use mux::pane::{
    self, CachePolicy, ForEachPaneLogicalLine, LogicalLine, Pane, PaneId, WithPaneLines,
};
use mux::renderable::{RenderableDimensions, StableCursorPosition};
use mux::tab::{PositionedPane, PositionedSplit};
use parking_lot::{MappedMutexGuard, Mutex, MutexGuard};
use rangeset::RangeSet;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::convert::TryFrom;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use termwiz::image::{ImageData, ImageDataType};
use termwiz::surface::SequenceNo;
use url::Url;
use wezterm_dynamic::{FromDynamic, FromDynamicOptions, ToDynamic, Value};
use wezterm_font::FontConfiguration;
use wezterm_term::color::ColorPalette;
use wezterm_term::{KeyCode, KeyModifiers, Line, MouseEvent, StableRowIndex, TerminalSize};
use window::{DeadKeyStatus, Dimensions, WindowState};

// Keep driver configuration, callbacks, domains, launch commands and the
// environment in the host. Only the fields read by drawing cross this channel.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub(super) enum Setting {
    Null,
    Bool(bool),
    Uint(u64),
    Int(i64),
    Real(f64),
    Text(String),
    List(Vec<Setting>),
    Map(Vec<(Setting, Setting)>),
}

pub(super) fn resolve_display<T: FromDynamic>(display: &Setting) -> anyhow::Result<T> {
    Ok(T::from_dynamic(
        &Value::from(display.clone()),
        FromDynamicOptions {
            unknown_fields: wezterm_dynamic::UnknownFieldAction::Deny,
            ..Default::default()
        },
    )?)
}

impl From<Value> for Setting {
    fn from(v: Value) -> Self {
        match v {
            Value::Null => Self::Null,
            Value::Bool(b) => Self::Bool(b),
            Value::I64(n) => Self::Int(n),
            Value::U64(n) => Self::Uint(n),
            Value::F64(n) => Self::Real(n.0),
            Value::String(s) => Self::Text(s),
            Value::Array(a) => Self::List(a.into_iter().map(Into::into).collect()),
            Value::Object(o) => {
                Self::Map(o.into_iter().map(|(k, v)| (k.into(), v.into())).collect())
            }
        }
    }
}
impl From<Setting> for Value {
    fn from(s: Setting) -> Self {
        match s {
            Setting::Null => Self::Null,
            Setting::Bool(v) => Self::Bool(v),
            Setting::Uint(n) => Self::U64(n),
            Setting::Int(n) => Self::I64(n),
            Setting::Real(n) => Self::F64(n.into()),
            Setting::Text(s) => Self::String(s),
            Setting::List(a) => Self::Array(a.into_iter().map(Self::from).collect()),
            Setting::Map(o) => Self::Object(
                o.into_iter()
                    .map(|(k, v)| (Self::from(k), Self::from(v)))
                    .collect::<BTreeMap<_, _>>()
                    .into(),
            ),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct Appearance {
    settings: BTreeMap<String, Setting>,
    // User-facing color strings can round a channel to eight bits.
    // Keep the resolved panel colors in their original precision.
    palette: [config::SrgbaTuple; 2],
    characters: [config::SrgbaTuple; 2],
    panes: [config::SrgbaTuple; 2],
}

macro_rules! rendering_fields {
    ($($name:ident),+ $(,)?) => {
        impl Appearance{
            fn capture(config:&Config)->Self{
                let mut values=BTreeMap::new();
                $(values.insert(stringify!($name).into(),config.$name.to_dynamic().into());)+
                Self{
                    settings:values,
                    palette:[config.command_palette_fg_color.into(),config.command_palette_bg_color.into()],
                    characters:[config.char_select_fg_color.into(),config.char_select_bg_color.into()],
                    panes:[config.pane_select_fg_color.into(),config.pane_select_bg_color.into()],
                }
            }
            fn resolve_config(&self)->anyhow::Result<Config>{
                let mut settings=self.settings.clone();
                let mut fields=BTreeMap::new();
                $(
                    let v=settings.remove(stringify!($name)).context(concat!("missing ",stringify!($name)))?;
                    fields.insert(Value::String(stringify!($name).into()),Value::from(v));
                )+
                ensure!(settings.is_empty(),"unknown display setting");
                let mut cfg=Config::from_dynamic(&Value::Object(fields.into()),FromDynamicOptions{
                    unknown_fields:wezterm_dynamic::UnknownFieldAction::Deny,
                    ..Default::default()
                })?;
                // Font fallback can post a system notification. The renderer
                // has no application UI and must never request notification
                // permission or report the contents of an uncommitted panel.
                cfg.warn_about_missing_glyphs=false;
                [cfg.command_palette_fg_color,cfg.command_palette_bg_color]=self.palette.map(Into::into);
                [cfg.char_select_fg_color,cfg.char_select_bg_color]=self.characters.map(Into::into);
                [cfg.pane_select_fg_color,cfg.pane_select_bg_color]=self.panes.map(Into::into);
                Ok(cfg)
            }
            fn resolve(&self)->anyhow::Result<ConfigHandle>{
                Ok(ConfigHandle::from_config(self.resolve_config()?))
            }
        }
    }
}

// The font backends, synthetic glyphs and animation clock read these
// through config::configuration(), even for windows with local overrides.
// Never publish one window's overrides as another window's defaults.
macro_rules! process_fields {
    ($($name:ident),+ $(,)?) => {
        #[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
        #[serde(deny_unknown_fields)]
        struct DrawingDefaults {
            $($name: Setting,)+
        }

        impl DrawingDefaults {
            fn capture(global: &Config) -> Self {
                Self { $($name: global.$name.to_dynamic().into(),)+ }
            }

            fn resolve(&self) -> anyhow::Result<Config> {
                let mut global = Config::default();
                $(global.$name = FromDynamic::from_dynamic(
                    &Value::from(self.$name.clone()), FromDynamicOptions::default()
                )?;)+
                global.warn_about_missing_glyphs = false;
                Ok(global)
            }

            fn install(&self) -> anyhow::Result<usize> {
                let current = config::configuration();
                if current.warn_about_missing_glyphs || *self != Self::capture(&current) {
                    config::use_this_configuration(self.resolve()?);
                    return Ok(config::configuration().generation());
                }
                Ok(current.generation())
            }
        }
    }
}

process_fields!(
    font_colr_rasterizer,
    freetype_load_target,
    freetype_render_target,
    freetype_load_flags,
    freetype_interpreter_version,
    freetype_pcf_long_family_names,
    ignore_svg_fonts,
    custom_block_glyphs,
    anti_alias_custom_block_glyphs,
    animation_fps,
);

rendering_fields!(
    font_size,
    line_height,
    cell_width,
    font,
    font_rules,
    font_dirs,
    font_locator,
    font_rasterizer,
    font_shaper,
    font_colr_rasterizer,
    display_pixel_geometry,
    freetype_load_target,
    freetype_render_target,
    freetype_load_flags,
    freetype_interpreter_version,
    freetype_pcf_long_family_names,
    harfbuzz_features,
    allow_square_glyphs_to_overflow_width,
    ignore_svg_fonts,
    sort_fallback_fonts_by_coverage,
    search_font_dirs_for_fallback,
    use_cap_height_to_scale_fallback_fonts,
    animation_fps,
    max_fps,
    shape_cache_size,
    line_state_cache_size,
    line_quad_cache_size,
    line_to_ele_shape_cache_size,
    glyph_cache_image_cache_size,
    bold_brightens_ansi_colors,
    custom_block_glyphs,
    anti_alias_custom_block_glyphs,
    underline_thickness,
    underline_position,
    strikethrough_position,
    window_frame,
    char_select_font,
    char_select_font_size,
    command_palette_font,
    command_palette_font_size,
    command_palette_line_height,
    command_palette_rows,
    pane_select_font,
    pane_select_font_size,
    window_decorations,
    integrated_title_buttons,
    integrated_title_button_alignment,
    integrated_title_button_style,
    integrated_title_button_color,
    tab_bar_style,
    tab_bar_at_bottom,
    use_fancy_tab_bar,
    fancy_tab_bar_style,
    tab_group_expand_active,
    quick_select_alphabet,
    colors,
    resolved_palette,
    tab_max_width,
    tab_min_width,
    tab_bar_status_width,
    show_tab_index_in_tab_bar,
    tab_and_split_indices_are_zero_based,
    show_close_tab_button_in_tabs,
    enable_scroll_bar,
    min_scroll_bar_height,
    window_padding,
    command_drawer_strip,
    window_content_alignment,
    window_background_opacity,
    foreground_text_hsb,
    inactive_pane_hsb,
    text_background_opacity,
    text_min_contrast_ratio,
    cursor_thickness,
    webgpu_shader_animation_duration_ms,
    cursor_blink_rate,
    cursor_blink_ease_in,
    cursor_blink_ease_out,
    force_reverse_video_cursor,
    reverse_video_cursor_min_contrast,
    default_cursor_style,
    text_blink_rate,
    text_blink_rate_rapid,
    text_blink_ease_in,
    text_blink_ease_out,
    text_blink_rapid_ease_in,
    text_blink_rapid_ease_out,
    unicode_version,
    treat_east_asian_ambiguous_width_as_wide,
    experimental_pixel_positioning,
    bidi_enabled,
    bidi_direction,
    detect_password_input,
    cell_widths,
    background,
    visual_bell,
);

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PaneScene {
    id: PaneId,
    index: usize,
    active: bool,
    zoomed: bool,
    left: usize,
    top: usize,
    width: usize,
    height: usize,
    // A sliding drawer ends between two columns.
    pixel_width: usize,
    cursor: StableCursorPosition,
    dimensions: RenderableDimensions,
    palette: ColorPalette,
    viewport: Option<StableRowIndex>,
    selection: Option<SelectionRange>,
    // Only the owner needs the link destination and the preview helper.
    highlight: Option<Vec<(StableRowIndex, Range<usize>)>>,
    rectangular: bool,
    password: bool,
    hovered_cells: Vec<(usize, usize)>,
    bell: Option<Duration>,
    seqno: SequenceNo,
    lines: Vec<Line>,
}

fn hovered_cells(
    lines: &[Line],
    current: Option<&Arc<termwiz::hyperlink::Hyperlink>>,
) -> Vec<(usize, usize)> {
    let mut cells = Vec::new();
    if let Some(active) = current {
        for (y, line) in lines.iter().enumerate() {
            for cell in line.visible_cells() {
                if cell
                    .attrs()
                    .hyperlink()
                    .is_some_and(|link| Arc::ptr_eq(link, active))
                {
                    cells.push((y, cell.cell_index()));
                }
            }
        }
    }
    cells
}

impl PaneScene {
    // Equal URL strings may belong to distinct links. Restore only the
    // cells that belonged to the same instance in the window process.
    fn restore_hover(
        &mut self,
        current: &mut Option<Arc<termwiz::hyperlink::Hyperlink>>,
    ) -> anyhow::Result<()> {
        for &(row, col) in &self.hovered_cells {
            let cell = self
                .lines
                .get_mut(row)
                .and_then(|l| l.cells_mut_for_attr_changes_only().get_mut(col))
                .context("invalid hover position")?;
            let link = cell.attrs().hyperlink().context("missing hovered link")?;
            let same = current.get_or_insert_with(|| link.clone());
            ensure!(**same == **link, "mixed hover targets");
            if !Arc::ptr_eq(same, link) {
                cell.attrs_mut().set_hyperlink(Some(same.clone()));
            }
        }
        Ok(())
    }
    fn first(&self) -> StableRowIndex {
        self.viewport.unwrap_or(self.dimensions.physical_top)
    }
    fn row(&self, index: StableRowIndex) -> Option<&Line> {
        self.lines
            .get(usize::try_from(index.checked_sub(self.first())?).ok()?)
    }

    fn positioned(self) -> PositionedPane {
        PositionedPane {
            index: self.index,
            is_active: self.active,
            is_zoomed: self.zoomed,
            left: self.left,
            top: self.top,
            width: self.width,
            height: self.height,
            pixel_width: self.pixel_width,
            pixel_height: self.dimensions.pixel_height,
            pane: Arc::new(DrawingPane {
                data: self,
                sink: Mutex::new(std::io::sink()),
            }),
        }
    }
}

struct DrawingPane {
    data: PaneScene,
    sink: Mutex<std::io::Sink>,
}

impl Pane for DrawingPane {
    fn pane_id(&self) -> PaneId {
        self.data.id
    }
    fn get_cursor_position(&self) -> StableCursorPosition {
        self.data.cursor
    }
    fn get_current_seqno(&self) -> SequenceNo {
        self.data.seqno
    }
    fn get_changed_since(
        &self,
        _lines: Range<StableRowIndex>,
        _seqno: SequenceNo,
    ) -> RangeSet<StableRowIndex> {
        RangeSet::new()
    }
    fn get_lines(&self, lines: Range<StableRowIndex>) -> (StableRowIndex, Vec<Line>) {
        let first = self.data.first();
        let start = lines.start.saturating_sub(first).max(0) as usize;
        let end = lines.end.saturating_sub(first).max(0) as usize;
        (
            lines.start.max(first),
            self.data
                .lines
                .get(start..end.min(self.data.lines.len()))
                .unwrap_or_default()
                .to_vec(),
        )
    }
    // The owner has already resolved hyperlinks across logical lines.
    // A wrapped row at the viewport edge has no continuation in this copy.
    fn apply_hyperlinks(&self, _: Range<StableRowIndex>, _: &[termwiz::hyperlink::Rule]) {}

    fn with_lines_mut(&self, lines: Range<StableRowIndex>, callback: &mut dyn WithPaneLines) {
        pane::impl_with_lines_via_get_lines(self, lines, callback)
    }
    fn for_each_logical_line_in_stable_range_mut(
        &self,
        lines: Range<StableRowIndex>,
        callback: &mut dyn ForEachPaneLogicalLine,
    ) {
        pane::impl_for_each_logical_line_via_get_logical_lines(self, lines, callback)
    }
    fn get_logical_lines(&self, lines: Range<StableRowIndex>) -> Vec<LogicalLine> {
        pane::impl_get_logical_lines_via_get_lines(self, lines)
    }
    fn get_dimensions(&self) -> RenderableDimensions {
        self.data.dimensions
    }
    fn get_title(&self) -> String {
        String::new()
    }
    fn password_input(&self) -> Option<bool> {
        Some(self.data.password)
    }
    fn is_dead(&self) -> bool {
        false
    }
    fn palette(&self) -> ColorPalette {
        self.data.palette.clone()
    }
    fn domain_id(&self) -> DomainId {
        0
    }
    fn is_mouse_grabbed(&self) -> bool {
        false
    }
    fn is_alt_screen_active(&self) -> bool {
        false
    }
    fn get_current_working_dir(&self, _: CachePolicy) -> Option<Url> {
        None
    }
    fn send_paste(&self, _: &str) -> anyhow::Result<()> {
        bail!("read-only view")
    }
    fn reader(&self) -> anyhow::Result<Option<Box<dyn std::io::Read + Send>>> {
        Ok(None)
    }
    fn writer(&self) -> MappedMutexGuard<'_, dyn std::io::Write> {
        MutexGuard::map(self.sink.lock(), |s| s as &mut dyn std::io::Write)
    }
    fn resize(&self, _: TerminalSize) -> anyhow::Result<()> {
        bail!("read-only view")
    }
    fn key_down(&self, _: KeyCode, _: KeyModifiers) -> anyhow::Result<()> {
        bail!("read-only view")
    }
    fn key_up(&self, _: KeyCode, _: KeyModifiers) -> anyhow::Result<()> {
        bail!("read-only view")
    }
    fn mouse_event(&self, _: MouseEvent) -> anyhow::Result<()> {
        bail!("read-only view")
    }
}

/// The worker only receives presentation data. In particular, the palette
/// carries the visible descriptions and shortcuts but no executable actions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
enum Panel {
    Commands(super::palette::PaletteView),
    Characters(super::charselect::CharacterView),
    Panes(super::paneselect::PaneLabels),
    Picker(super::picker::PickerView),
    Cards(super::card_grid::CardGridView),
    Group(super::tabgrouppopup::PopupView),
    GroupHints(Option<mux::tab::TabId>),
}

impl Panel {
    fn capture(term: &mut TermWindow) -> anyhow::Result<Option<Self>> {
        let Some(modal) = term.get_modal() else {
            return Ok(None);
        };
        if let Some(commands) = modal.downcast_ref::<super::palette::CommandPalette>() {
            return Ok(Some(Self::Commands(commands.presentation(term)?)));
        }
        if let Some(characters) = modal.downcast_ref::<super::charselect::CharSelector>() {
            return Ok(Some(Self::Characters(characters.presentation(term)?)));
        }
        if let Some(panes) = modal.downcast_ref::<super::paneselect::PaneSelector>() {
            return Ok(Some(Self::Panes(panes.presentation())));
        }
        if let Some(picker) = modal.downcast_ref::<super::picker::PickerModal>() {
            return Ok(Some(Self::Picker(picker.presentation())));
        }
        if let Some(grid) = modal.downcast_ref::<super::card_grid::CardGridModal>() {
            return Ok(Some(Self::Cards(grid.presentation())));
        }
        if let Some(popup) = modal.downcast_ref::<super::tabgrouppopup::TabGroupPopup>() {
            anyhow::ensure!(
                term.tab_bar.folded_group_of(popup.tab_id).is_some(),
                "group no longer present"
            );
            return Ok(Some(Self::Group(popup.presentation())));
        }
        if let Some(hints) = modal.downcast_ref::<super::tabgrouphints::TabGroupHints>() {
            ensure!(!term.tab_bar.folded().is_empty(), "missing folded groups");
            return Ok(Some(Self::GroupHints(hints.opened_on)));
        }
        bail!("unrecognized open panel")
    }

    fn paint(&self, view: &mut TermWindow, positions: &[PositionedPane]) -> anyhow::Result<()> {
        let elements = match self {
            // These projections retain their font cache and use paint_modal
            // during the regular render pass. No live action was installed.
            Self::Picker(_) | Self::Cards(_) => return Ok(()),
            Self::GroupHints(_) => {
                ensure!(
                    view.tab_group_hints_open() && view.fancy_tab_bar_hinted,
                    "group hints were not drawn"
                );
                return Ok(());
            }
            Self::Group(group) => {
                // The tab bar lays out its popup against the measured item,
                // then the regular modal pass paints it above the terminal.
                anyhow::ensure!(group.is_drawn(view), "missing group popup");
                return Ok(());
            }
            Self::Commands(commands) => super::palette::CommandPalette::compute(view, commands)?,
            Self::Characters(chars) => super::charselect::CharSelector::compute(view, chars)?,
            Self::Panes(labels) => {
                super::paneselect::PaneSelector::compute(view, labels, positions)?
            }
        };
        view.paint_panel_elements(&elements)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WindowScene {
    panel: Option<Panel>,
    modal_revision: u64,
    pointer: Option<[isize; 2]>,
    appearance: Appearance,
    defaults: DrawingDefaults,
    #[serde(skip)]
    backgrounds: Vec<Arc<ImageData>>,
    // Each source can change independently even if it started with
    // identical pixels. The worker retains only this view's visible images.
    image_versions: BTreeMap<ImageSource, Digest>,
    #[serde(skip)]
    resolved_images: BTreeMap<Digest, Arc<ImageData>>,
    effect: Option<Effect>,
    age: Duration,
    sampled_at: Duration,
    motion: Option<ShadertoyInputs<Duration>>,
    pub extent: Extent,
    dpi: usize,
    font_scale: f64,
    terminal: TerminalSize,
    flags: u8,
    focused: bool,
    leader_until: Option<Duration>,
    show_tabs: bool,
    tab_rows: usize,
    tabs: TabBarState,
    splits: Vec<PositionedSplit>,
    palette: ColorPalette,
    panes: Vec<PaneScene>,
    composing: Option<String>,
    scroll: bool,
    border: [usize; 4],
}

impl TermWindow {
    pub(crate) fn capture_scene(
        &mut self,
        images: mux::pane::ImageRequirement,
    ) -> anyhow::Result<(WindowScene, Vec<RenderingSource>)> {
        let displayed = self.get_panes_to_render();
        let mut panes = Vec::with_capacity(displayed.len());
        let mut sources = Vec::with_capacity(displayed.len());
        for pos in displayed {
            let pane = &pos.pane;
            let id = pane.pane_id();
            let dimensions = pane.get_dimensions();
            let viewport = self.get_viewport(id);
            let top = viewport.unwrap_or(dimensions.physical_top);
            let bottom = top
                .checked_add(dimensions.viewport_rows as isize)
                .context("row overflow")?;
            ensure!(
                !pane.is_dead() && dimensions.viewport_rows > 0,
                "pane unavailable"
            );
            pane.apply_hyperlinks(top..bottom, &self.config.hyperlink_rules);
            let seqno = pane.get_current_seqno();
            let (first, lines) = pane::impl_get_lines_via_with_lines(&**pane, top..bottom);
            ensure!(
                first == top
                    && lines.len() == dimensions.viewport_rows
                    && pane.get_dimensions() == dimensions
                    && pane.has_current_lines(top..bottom, seqno, images),
                "visible range changed while capturing"
            );
            let bell = self
                .pane_state(id)
                .bell_start
                .map(|start| start.saturating_duration_since(self.created));
            let (selection, rectangular, target) = self.paint_selection(&**pane);
            let cursor = pane.get_cursor_position();
            let password = self.config.detect_password_input
                && (top..bottom).contains(&cursor.y)
                && pane.password_input() == Some(true);
            sources.push(self.rendering_source(&pos, seqno));
            panes.push(PaneScene {
                id,
                index: pos.index,
                active: pos.is_active,
                zoomed: pos.is_zoomed,
                left: pos.left,
                top: pos.top,
                width: pos.width,
                height: pos.height,
                pixel_width: pos.pixel_width,
                cursor,
                dimensions,
                palette: pane.palette(),
                viewport,
                selection,
                highlight: target.map(|target| target.visible_cells(top..bottom, dimensions.cols)),
                rectangular,
                password,
                bell,
                hovered_cells: hovered_cells(&lines, self.current_highlight.as_ref()),
                seqno,
                lines,
            });
        }
        let border = self
            .os_parameters
            .as_ref()
            .and_then(|p| p.border_dimensions.clone())
            .unwrap_or_default();
        let mut appearance = Appearance::capture(&self.config);
        // A file can disappear after loading, or a configured layer can
        // fail to load. Transfer the layers that the window actually uses.
        let mut backgrounds = Vec::new();
        let mut definitions = Vec::new();
        for layer in &self.window_background {
            backgrounds.push(layer.source.clone());
            definitions.push(layer.def.clone());
        }
        appearance
            .settings
            .insert("background".to_owned(), definitions.to_dynamic().into());
        let scene = WindowScene {
            panel: Panel::capture(self)?,
            modal_revision: self.modal_revision.get(),
            pointer: self
                .current_mouse_event
                .as_ref()
                .filter(|_| {
                    matches!(
                        self.current_mouse_capture,
                        None | Some(super::MouseCapture::UI)
                    )
                })
                .map(|e| [e.coords.x, e.coords.y]),
            appearance,
            defaults: DrawingDefaults::capture(&config::configuration()),
            backgrounds,
            image_versions: BTreeMap::new(),
            resolved_images: BTreeMap::new(),
            effect: self
                .webgpu
                .as_deref()
                .map(Effect::active)
                .transpose()?
                .flatten(),
            age: self.created.elapsed(),
            sampled_at: uptime()?,
            motion: if self.has_pane_shader() {
                Some(self.shader_inputs.borrow().snapshot(self.created)?)
            } else {
                None
            },
            extent: Extent {
                width: self.dimensions.pixel_width as u32,
                height: self.dimensions.pixel_height as u32,
            },
            dpi: self.dimensions.dpi,
            font_scale: self.fonts.get_font_scale(),
            terminal: self.terminal_size,
            flags: self.window_state.bits(),
            focused: self.focused.is_some(),
            leader_until: self
                .leader_is_down
                .and_then(|expiry| expiry.checked_duration_since(self.created)),
            show_tabs: self.show_tab_bar,
            tab_rows: self.effective_tab_bar_rows(),
            tabs: self.tab_bar.clone(),
            splits: self.get_splits(),
            palette: self.palette().clone(),
            panes,
            composing: match &self.dead_key_status {
                DeadKeyStatus::Composing(s) => Some(s.clone()),
                _ => None,
            },
            scroll: self.show_scroll_bar,
            border: [
                border.top.get(),
                border.left.get(),
                border.bottom.get(),
                border.right.get(),
            ],
        };
        scene.validate()?;
        Ok((scene, sources))
    }
}

impl WindowScene {
    fn validate(&self) -> anyhow::Result<()> {
        ensure!(self.tab_rows > 0, "missing tab bar rows");
        ensure!(
            self.dpi != 0 && self.font_scale > 0. && self.font_scale.is_finite(),
            "invalid display scaling"
        );
        ensure!(
            !self.panes.is_empty() && self.panes.iter().filter(|p| p.active).count() == 1,
            "missing active view"
        );
        let mut ids = std::collections::HashSet::new();
        for pane in &self.panes {
            ensure!(
                ids.insert(pane.id)
                    && pane.dimensions.viewport_rows > 0
                    && pane.dimensions.cols > 0
                    && pane.lines.len() == pane.dimensions.viewport_rows,
                "incomplete or duplicate pane"
            );
            ensure!(
                pane.first() >= pane.dimensions.scrollback_top
                    && pane.first() <= pane.dimensions.physical_top,
                "visible rows out of range"
            );
            if let Some(cells) = &pane.highlight {
                let end = pane
                    .first()
                    .checked_add(pane.lines.len() as isize)
                    .context("invalid highlighted rows")?;
                ensure!(
                    cells.len() <= pane.lines.len()
                        && cells.windows(2).all(|pair| pair[0].0 < pair[1].0)
                        && cells
                            .iter()
                            .all(|(row, span)| (pane.first()..end).contains(row)
                                && !span.is_empty()
                                && span.end <= pane.dimensions.cols),
                    "invalid highlight cells"
                );
            }
        }
        Ok(())
    }
    fn dimensions(&self) -> Dimensions {
        Dimensions {
            pixel_width: self.extent.width as usize,
            pixel_height: self.extent.height as usize,
            dpi: self.dpi,
        }
    }

    pub(crate) fn example() -> Self {
        let cfg = Config::default_config();
        let extent = Extent {
            width: 640,
            height: 360,
        };
        let terminal = TerminalSize {
            rows: 9,
            cols: 42,
            pixel_width: 640,
            pixel_height: 360,
            dpi: 96,
        };
        let mut source = wezterm_term::Terminal::new(
            terminal,
            Arc::new(config::TermConfig::new()),
            "WezTerm",
            config::wezterm_version(),
            Box::new(Vec::new()),
        );
        for row in 0..18 {
            source
                .advance_bytes(format!("row {row:02} \x1b[32mvisible text\x1b[0m\r\n").as_bytes());
        }
        let dimensions = mux::renderable::terminal_get_dimensions(&mut source);
        let start = dimensions.physical_top - 3;
        let (first, lines) = mux::renderable::terminal_get_lines(&mut source, start..start + 9);
        assert_eq!(first, start);
        let palette = source.palette();
        Self {
            appearance: Appearance::capture(&cfg),
            defaults: DrawingDefaults::capture(&cfg),
            backgrounds: Vec::new(),
            image_versions: BTreeMap::new(),
            resolved_images: BTreeMap::new(),
            effect: None,
            age: Duration::ZERO,
            sampled_at: uptime().unwrap(),
            motion: None,
            extent,
            dpi: 96,
            font_scale: 1.0,
            terminal,
            flags: 0,
            panel: None,
            modal_revision: 0,
            pointer: None,
            focused: false,
            leader_until: None,
            show_tabs: false,
            tab_rows: 1,
            tabs: TabBarState::default(),
            splits: vec![],
            palette: palette.clone(),
            panes: vec![PaneScene {
                id: 1,
                index: 0,
                active: true,
                zoomed: false,
                left: 0,
                top: 0,
                width: 42,
                height: 9,
                pixel_width: dimensions.pixel_width,
                cursor: Default::default(),
                dimensions,
                palette,
                viewport: Some(first),
                selection: None,
                highlight: None,
                rectangular: false,
                password: false,
                hovered_cells: Vec::new(),
                bell: None,
                seqno: 1,
                lines,
            }],
            composing: None,
            scroll: false,
            border: [0; 4],
        }
    }
}

/// The text input rectangle and hit regions belong to the texture that
/// produced them. Later output can already have moved the live cursor.
#[derive(Serialize, Deserialize, Debug)]
enum PanelLayout {
    Other,
    Picker {
        visible: usize,
        top: usize,
    },
    Cards {
        columns: usize,
        per_page: usize,
        page: usize,
    },
}
impl PanelLayout {
    fn measured(view: &TermWindow) -> Self {
        if let Some(modal) = view.get_modal() {
            if let Some(picker) = modal.downcast_ref::<super::picker::PickerModal>() {
                let (visible, top) = picker.measurements();
                return Self::Picker { visible, top };
            }
            if let Some(grid) = modal.downcast_ref::<super::card_grid::CardGridModal>() {
                let (columns, per_page, page) = grid.measurements();
                return Self::Cards {
                    columns,
                    per_page,
                    page,
                };
            }
        }
        Self::Other
    }

    fn matches(&self, model: &Option<Panel>) -> bool {
        match (self, model) {
            (Self::Picker { visible, top }, Some(Panel::Picker(model))) => {
                model.check_measurements(*visible, *top)
            }
            (
                Self::Cards {
                    columns,
                    per_page,
                    page,
                },
                Some(Panel::Cards(model)),
            ) => model.check_measurements(*columns, *per_page, *page),
            (Self::Other, Some(Panel::Picker(_) | Panel::Cards(_))) => false,
            (Self::Other, _) => true,
            _ => false,
        }
    }

    fn apply(&self, view: &TermWindow) {
        let Some(modal) = view.get_modal() else {
            return;
        };
        match self {
            Self::Picker { visible, top } => {
                if let Some(picker) = modal.downcast_ref::<super::picker::PickerModal>() {
                    picker.set_measurements(*visible, *top)
                }
            }
            Self::Cards {
                columns,
                per_page,
                page,
            } => {
                if let Some(grid) = modal.downcast_ref::<super::card_grid::CardGridModal>() {
                    grid.set_measurements(*columns, *per_page, *page)
                }
            }
            Self::Other => {}
        }
    }
}

#[derive(Serialize, Deserialize, Debug)]
pub(crate) struct FrameLayout {
    panel: PanelLayout,
    pub hits: Vec<super::UIItem>,
    tab_fit: Option<super::render::fancy_tab_bar::TabBarFit>,
    caret: [isize; 4],
    next_animation: Option<Duration>,
    motion: Option<ShadertoyInputs<Duration>>,
    popup: Option<super::tabgrouppopup::PopupLayout>,
    paint_time: std::time::Duration,
}

impl FrameLayout {
    fn caret(&self) -> window::Rect {
        let [x, y, w, h] = self.caret;
        window::Rect::new(window::Point::new(x, y), window::Size::new(w, h))
    }

    pub(crate) fn matches(&self, term: &TermWindow, scene: &WindowScene) -> bool {
        if scene.show_tabs && !scene.tabs.group_members().eq(term.tab_bar.group_members()) {
            return false;
        }
        let Some(index) = scene.panes.iter().position(|p| p.active) else {
            return false;
        };
        let active = &scene.panes[index];
        let cells = scene
            .panes
            .iter()
            .map(|p| [p.left, p.top, p.width, p.height]);
        let Ok(expected) = term.cursor_rect(
            active.cursor,
            active.first(),
            active.left,
            active.top,
            active.height,
            covers_earlier(cells, index),
        ) else {
            return false;
        };
        match (&self.popup, &scene.panel) {
            (Some(layout), Some(Panel::Group(group))) if layout.matches(group, &scene.tabs) => {}
            (None, Some(Panel::Group(_))) | (Some(_), _) => return false,
            _ => {}
        }
        match (&self.motion, &scene.effect) {
            (Some(frame), Some(Effect::Pane(_)))
                if frame.covers(scene.panes.iter().map(|p| p.id))
                    && frame.restore(term.created).is_ok() => {}
            (None, Some(Effect::Pane(_))) | (Some(_), _) => return false,
            _ => {}
        }
        if scene.show_tabs
            && (scene.tabs.tab_ids != term.tab_bar.tab_ids
                || !mux::Mux::try_get()
                    .and_then(|mux| {
                        mux.get_window(term.mux_window_id).map(|window| {
                            window.iter_tabs().map(|tab| tab.tab_id()).eq(scene
                                .tabs
                                .tab_ids
                                .iter()
                                .copied())
                        })
                    })
                    .unwrap_or(false))
        {
            return false;
        }
        let wants_fit =
            scene.show_tabs && term.config.use_fancy_tab_bar && term.config.tab_min_width > 0;
        if match &self.tab_fit {
            Some(fit) => !wants_fit || !term.accepts_tab_bar_fit(fit),
            None => wants_fit && !term.tab_bar.items().is_empty(),
        } {
            return false;
        }
        self.panel.matches(&scene.panel)
            && self.caret() == expected
            && self
                .hits
                .iter()
                .all(|h| h.x.checked_add(h.width).is_some() && h.y.checked_add(h.height).is_some())
    }
}

// Both processes use the machine's uptime. Include queueing and pipeline
// compilation time when reproducing the window's clock in the child.
fn uptime() -> anyhow::Result<Duration> {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    ensure!(
        unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut now) } == 0,
        "system clock unavailable"
    );
    Ok(Duration::new(now.tv_sec as u64, now.tv_nsec as u32))
}

pub(crate) struct ScenePainter {
    view: TermWindow,
    appearance: Appearance,
    effect: Option<Effect>,
    defaults: DrawingDefaults,
    defaults_generation: usize,
    pane_palettes: Vec<(PaneId, ColorPalette)>,
    font_scale: f64,
}

impl ScenePainter {
    pub fn new(
        scene: &WindowScene,
        adapter: &wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
        place_tabs: super::render::fancy_tab_bar::TabPlacement,
    ) -> anyhow::Result<Self> {
        scene.validate()?;
        let dimensions = scene.dimensions();
        let defaults_generation = scene.defaults.install()?;
        let config = scene.appearance.resolve()?;
        let fonts = Rc::new(FontConfiguration::new(Some(config.clone()), scene.dpi)?);
        fonts.change_scaling(scene.font_scale, scene.dpi);
        let metrics = RenderMetrics::new(&fonts)?;
        let background = scene.background_layers(&config)?;
        let mut view = TermWindow::with_dimensions(
            0,
            config,
            dimensions,
            scene.terminal,
            metrics,
            fonts,
            background,
            scene.show_tabs,
            String::new(),
        );
        let gpu = Rc::new(WebGpuState::offscreen(adapter, device, queue, dimensions)?);
        if let Some(effect) = &scene.effect {
            effect.load(&gpu)?;
        }
        view.render_state = Some(RenderState::new(
            RenderContext::WebGpu(gpu.clone()),
            &view.fonts,
            &view.render_metrics,
            ATLAS_SIZE,
        )?);
        view.webgpu = Some(gpu);
        view.place_tabs = place_tabs;
        Ok(Self {
            view,
            appearance: scene.appearance.clone(),
            effect: scene.effect.clone(),
            defaults: scene.defaults.clone(),
            defaults_generation,
            pane_palettes: Vec::new(),
            font_scale: scene.font_scale,
        })
    }
    pub fn matches(&self, scene: &WindowScene) -> bool {
        self.view.dimensions.dpi == scene.dpi
            && self.appearance == scene.appearance
            && self.effect == scene.effect
            && self.defaults == scene.defaults
            && self.font_scale == scene.font_scale
    }

    pub fn paint(
        &mut self,
        scene: WindowScene,
        target: &wgpu::Texture,
    ) -> anyhow::Result<FrameLayout> {
        let paint_started = Instant::now();
        scene.validate()?;
        if self.defaults_generation != config::configuration().generation() {
            self.defaults_generation = self.defaults.install()?;
        }
        let view = &mut self.view;
        let elapsed = uptime()?
            .checked_sub(scene.sampled_at)
            .context("future frame sample")?;
        view.created = Instant::now()
            .checked_sub(
                scene
                    .age
                    .checked_add(elapsed)
                    .context("window clock overflow")?,
            )
            .context("invalid window clock")?;
        match (&scene.motion, &scene.effect) {
            (Some(frame), Some(Effect::Pane(_))) => {
                *view.shader_inputs.borrow_mut() = frame.restore(view.created)?;
            }
            (None, Some(Effect::Pane(_))) | (Some(_), _) => bail!("shader state mismatch"),
            _ => {}
        }
        view.has_animation.borrow_mut().take();
        let dimensions = scene.dimensions();
        if view.dimensions != dimensions {
            view.webgpu
                .as_ref()
                .context("no offscreen device")?
                .resize(dimensions);
            view.dimensions = dimensions;
            view.invalidate_modal();
            view.invalidate_fancy_tab_bar();
            view.line_quad_cache.borrow_mut().clear();
        }
        if view.window_background.len() != scene.backgrounds.len()
            || view
                .window_background
                .iter()
                .zip(&scene.backgrounds)
                .any(|(a, b)| !Arc::ptr_eq(&a.source, b))
        {
            view.window_background = scene.background_layers(&view.config)?;
        }
        view.window_state = WindowState::from_bits(scene.flags).context("invalid window state")?;
        // This value is only read for hover styling. Nothing dispatches it.
        view.current_mouse_event = scene.pointer.map(|[x, y]| window::MouseEvent {
            kind: window::MouseEventKind::Move,
            coords: window::Point::new(x, y),
            screen_coords: window::ScreenPoint::zero(),
            mouse_buttons: window::MouseButtons::empty(),
            modifiers: window::Modifiers::empty(),
        });
        let [top, left, bottom, right] = scene.border;
        let mut os = window::parameters::Parameters::default();
        os.border_dimensions = Some(window::parameters::Border {
            top: window::ULength::new(top),
            left: window::ULength::new(left),
            bottom: window::ULength::new(bottom),
            right: window::ULength::new(right),
            ..Default::default()
        });
        view.os_parameters = Some(os);
        view.leader_is_down = scene
            .leader_until
            .and_then(|at| view.created.checked_add(at));
        if view.focused.is_some() != scene.focused {
            view.quad_generation += 1;
            view.prev_cursor.bump();
            view.invalidate_fancy_tab_bar();
        }
        if view.palette.as_ref() != Some(&scene.palette)
            || self
                .pane_palettes
                .iter()
                .map(|(id, palette)| (*id, palette))
                .ne(scene.panes.iter().map(|p| (p.id, &p.palette)))
        {
            // OSC palette edits can recolor existing text without changing
            // the glyphs or attributes in any cached line.
            self.pane_palettes = scene
                .panes
                .iter()
                .map(|p| (p.id, p.palette.clone()))
                .collect();
            view.shape_generation += 1;
            view.shape_cache.borrow_mut().clear();
            view.line_to_ele_shape_cache.borrow_mut().clear();
            view.invalidate_fancy_tab_bar();
            view.invalidate_modal();
        }
        view.focused = if scene.focused {
            Some(view.focused.unwrap_or_else(Instant::now))
        } else {
            None
        };
        view.terminal_size = scene.terminal;
        view.show_tab_bar = scene.show_tabs;
        if view.effective_tab_bar_rows() != scene.tab_rows {
            super::set_tab_bar_rows_override(
                &mut view.tab_bar_rows_override,
                view.mux_window_id,
                Some(scene.tab_rows),
            );
            view.invalidate_fancy_tab_bar();
        }
        if !scene.show_tabs || !view.config.use_fancy_tab_bar {
            view.tab_bar_fit = None;
        }
        view.show_scroll_bar = scene.scroll;
        view.palette = Some(scene.palette);
        if view.tab_bar != scene.tabs {
            view.tab_bar = scene.tabs;
            view.invalidate_fancy_tab_bar();
        }
        view.dead_key_status = scene
            .composing
            .map(DeadKeyStatus::Composing)
            .unwrap_or(DeadKeyStatus::None);
        view.pane_state.borrow_mut().clear();
        let mut positions = Vec::with_capacity(scene.panes.len());
        let panel = scene.panel;
        let same = scene.modal_revision == view.modal_revision.get();
        match &panel {
            Some(Panel::Picker(model)) => model.install(view, same)?,
            Some(Panel::Cards(model)) => model.install(view, same)?,
            Some(Panel::Group(group)) => group.install(view),
            Some(Panel::GroupHints(active)) => {
                if !view.get_modal().is_some_and(|m| {
                    m.downcast_ref::<super::tabgrouphints::TabGroupHints>()
                        .is_some_and(|h| h.opened_on == *active)
                }) {
                    view.set_modal(Rc::new(super::tabgrouphints::TabGroupHints::new(*active)));
                    view.invalidate_fancy_tab_bar();
                }
            }
            _ if view.open_popup_tab().is_some() || view.tab_group_hints_open() => {
                view.modal.borrow_mut().take();
                view.invalidate_fancy_tab_bar();
            }
            _ => {
                view.modal.borrow_mut().take();
            }
        }
        view.modal_revision.set(scene.modal_revision);
        view.current_highlight = None;
        for mut p in scene.panes {
            p.restore_hover(&mut view.current_highlight)?;
            let mut state = view.pane_state(p.id);
            state.bell_start = p.bell.and_then(|at| view.created.checked_add(at));
            state.viewport = p.viewport;
            state.selection = Selection {
                range: p.selection,
                target: p.highlight.as_ref().map(|cells| {
                    Arc::new(crate::text_targets::TextTarget {
                        text: String::new(),
                        cells: cells.clone(),
                    })
                }),
                rectangular: p.rectangular,
                seqno: p.seqno,
                ..Default::default()
            };
            positions.push(p.positioned());
        }
        let active = positions
            .iter()
            .find(|p| p.is_active)
            .map(|p| p.pane.clone());
        loop {
            let result = view
                .paint_contents(positions.clone(), &scene.splits, active.clone(), false)
                .and_then(|()| match &panel {
                    Some(panel) => panel.paint(view, &positions),
                    None => Ok(()),
                });
            if let Err(err) = result {
                if let Some(&window::bitmaps::atlas::OutOfTextureSpace {
                    size: Some(size), ..
                }) = err.root_cause().downcast_ref()
                {
                    let state = view.render_state.as_mut().unwrap();
                    ensure!(
                        size > state.glyph_cache.borrow().atlas.size(),
                        "glyph atlas cannot grow"
                    );
                    state.recreate_texture_atlas(&view.fonts, &view.render_metrics, Some(size))?;
                } else if !err.root_cause().is::<wezterm_font::ClearShapeCache>() {
                    return Err(err);
                }
                // Cached modal elements retain sprites in the previous
                // atlas. A retry must rebuild their glyphs and hit boxes.
                view.invalidate_modal();
                view.invalidate_fancy_tab_bar();
                view.shape_generation += 1;
                view.shape_cache.borrow_mut().clear();
                view.line_to_ele_shape_cache.borrow_mut().clear();
                continue;
            }
            if !view.render_state.as_mut().unwrap().allocated_more_quads()? {
                break;
            }
        }
        let index = positions
            .iter()
            .position(|p| p.is_active)
            .context("missing active pane")?;
        let source = &positions[index];
        let rect = view.cursor_rect(
            source.pane.get_cursor_position(),
            view.get_viewport(source.pane.pane_id())
                .unwrap_or_else(|| source.pane.get_dimensions().physical_top),
            source.left,
            source.top,
            source.height,
            is_raised(&positions, index),
        )?;
        view.draw_into(target)?;
        let motion = if view.has_pane_shader() {
            Some(view.shader_inputs.borrow().snapshot(view.created)?)
        } else {
            None
        };
        Ok(FrameLayout {
            panel: PanelLayout::measured(view),
            motion,
            next_animation: view
                .has_animation
                .borrow()
                .map(|t| t.saturating_duration_since(view.created)),
            popup: super::tabgrouppopup::PopupLayout::measured(view),
            paint_time: paint_started.elapsed(),
            hits: std::mem::take(&mut view.ui_items),
            tab_fit: view.tab_bar_fit.clone(),
            caret: [
                rect.origin.x,
                rect.origin.y,
                rect.size.width,
                rect.size.height,
            ],
        })
    }
}

type Digest = [u8; 32];
type ImageSource = (PaneId, Option<u32>, Option<u32>, Digest);

// Frame edits refresh the frame hashes. Compare these and the timing
// metadata on redraw. Validate actual bytes when the revision is sent.
fn revision(data: &ImageDataType, encoded: Digest) -> Digest {
    let mut identity = Vec::new();
    match data {
        ImageDataType::EncodedFile(_) | ImageDataType::EncodedLease(_) => return encoded,
        ImageDataType::Rgba8 {
            width,
            height,
            hash,
            ..
        } => {
            identity.extend(width.to_le_bytes());
            identity.extend(height.to_le_bytes());
            identity.extend(hash);
        }
        ImageDataType::AnimRgba8 {
            width,
            height,
            durations,
            hashes,
            ..
        } => {
            identity.extend(width.to_le_bytes());
            identity.extend(height.to_le_bytes());
            for (hash, delay) in hashes.iter().zip(durations) {
                identity.extend(hash);
                identity.extend(delay.as_nanos().to_le_bytes());
            }
        }
    }
    ImageDataType::hash_bytes(&identity)
}

fn image_revision(source: &Arc<ImageData>) -> Digest {
    revision(&source.data(), source.hash())
}

// The baseline belongs to this exact view and pipe. A lost acknowledgement
// cannot implicitly advance either side. A fresh renderer always gets full rows.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SceneUpdate {
    previous: Option<u64>,
    reuse_panel: bool,
    reuse_effect: bool,
    reuse_tabs: bool,
    backgrounds: Vec<[u8; 32]>,
    scene: WindowScene,
    rows: Vec<codec::SerializedLines>,
    images: BTreeMap<Digest, (Digest, ImageDataType)>,
}

fn snapshot_image(image: &Arc<ImageData>) -> anyhow::Result<([u8; 32], ImageDataType)> {
    let data = match &*image.data() {
        ImageDataType::EncodedLease(lease) => ImageDataType::EncodedFile(lease.get_data()?),
        data => data.clone(),
    };
    Ok((data.compute_hash(), data))
}

impl WindowScene {
    fn background_layers(
        &self,
        config: &Config,
    ) -> anyhow::Result<Vec<super::background::LoadedBackgroundLayer>> {
        ensure!(
            self.backgrounds.len() == config.background.len(),
            "background layer count changed"
        );
        Ok(self
            .backgrounds
            .iter()
            .zip(&config.background)
            .map(|(source, def)| super::background::LoadedBackgroundLayer {
                source: source.clone(),
                def: def.clone(),
            })
            .collect())
    }

    fn previous_pane(&self, pane: &PaneScene) -> Option<&PaneScene> {
        self.panes
            .iter()
            .find(|old| old.id == pane.id && old.dimensions.cols == pane.dimensions.cols)
    }
    pub(crate) fn update(
        &self,
        previous: Option<(u64, &WindowScene)>,
    ) -> anyhow::Result<SceneUpdate> {
        let mut images = BTreeMap::new();
        let mut scene = self.clone();
        let reuse_panel = self.panel.is_some()
            && previous.is_some_and(|(_, old)| {
                old.modal_revision == self.modal_revision && old.panel == self.panel
            });
        if reuse_panel {
            scene.panel.take();
        }
        let reuse_effect =
            scene.effect.is_some() && previous.is_some_and(|(_, old)| old.effect == self.effect);
        if reuse_effect {
            scene.effect.take();
        }
        let reuse_tabs = previous.is_some_and(|(_, old)| old.tabs == self.tabs);
        if reuse_tabs {
            scene.tabs = TabBarState::default();
        }
        let mut backgrounds = Vec::with_capacity(scene.backgrounds.len());
        for layer in &scene.backgrounds {
            let key = image_revision(layer);
            backgrounds.push(key);
            if !previous
                .is_some_and(|(_, old)| old.backgrounds.iter().any(|v| image_revision(v) == key))
            {
                if let std::collections::btree_map::Entry::Vacant(entry) = images.entry(key) {
                    entry.insert(snapshot_image(layer)?);
                }
            }
        }
        scene.image_versions.clear();
        scene.resolved_images.clear();
        // An image spanning many cells needs just one metadata scan.
        // This map dies before any of the source Arcs can be released.
        let mut revisions = BTreeMap::new();
        let mut rows = Vec::with_capacity(scene.panes.len());
        for pane in &mut scene.panes {
            let old = previous.and_then(|(_, s)| s.previous_pane(pane));
            let top = pane.first();
            let mut patch = vec![];
            for (i, line) in std::mem::take(&mut pane.lines).into_iter().enumerate() {
                let row = top
                    .checked_add(i as isize)
                    .context("visible row overflow")?;
                let unchanged = old.and_then(|p| p.row(row)) == Some(&line);
                let mut image_changed = false;
                for cell in line.visible_cells() {
                    for im in cell.attrs().images().unwrap_or_default() {
                        let src = im.image_data();
                        let key = (pane.id, im.image_id(), im.placement_id(), src.hash());
                        let current = *revisions
                            .entry(Arc::as_ptr(src))
                            .or_insert_with(|| image_revision(src));
                        if let Some(seen) = scene.image_versions.insert(key, current) {
                            ensure!(seen == current, "ambiguous image source");
                        }
                        if previous.and_then(|(_, old)| old.image_versions.get(&key))
                            != Some(&current)
                        {
                            image_changed = true;
                            if let std::collections::btree_map::Entry::Vacant(entry) =
                                images.entry(current)
                            {
                                entry.insert(snapshot_image(src)?);
                            }
                        }
                    }
                }
                if unchanged && !image_changed {
                    continue;
                }
                patch.push((row, line));
            }
            rows.push(codec::SerializedLines::from(patch));
        }
        Ok(SceneUpdate {
            previous: previous.map(|v| v.0),
            reuse_panel,
            reuse_effect,
            reuse_tabs,
            backgrounds,
            scene,
            rows,
            images,
        })
    }

    pub(crate) fn select_example(&mut self) {
        let pane = &mut self.panes[0];
        let y = pane.first() + 1;
        pane.selection = Some(SelectionRange {
            start: crate::selection::SelectionCoordinate::x_y(2, y),
            end: crate::selection::SelectionCoordinate::x_y(11, y + 1),
        });
    }

    pub(crate) fn blank(&mut self) {
        for pane in &mut self.panes {
            for line in &mut pane.lines {
                *line = Line::with_width(pane.dimensions.cols, 0);
            }
        }
    }
}

// A window can draw a temporary loading sprite while decoding. A renderer
// cannot report such a frame as ready. Decode on the windowless worker,
// without a disk lease or a wait on the AppKit thread.
fn resolve_image(
    data: termwiz::image::ImageDataType,
    hash: [u8; 32],
    remaining: &mut usize,
) -> anyhow::Result<Arc<termwiz::image::ImageData>> {
    use termwiz::image::{ImageData, ImageDataType};
    ensure!(
        !matches!(data, ImageDataType::EncodedLease(_)),
        "foreign image lease"
    );
    let image = Arc::new(ImageData::with_data(data));
    ensure!(image.hash() == hash, "wrong image data");
    {
        let mut raw = image.data();
        let (width, height) = raw.dimensions().context("invalid image dimensions")?;
        let bytes = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .filter(|n| *n != 0 && *n <= *remaining)
            .context("invalid decoded image size")?;
        match &mut *raw {
            ImageDataType::EncodedFile(buf) => {
                let reader = image::ImageReader::new(std::io::Cursor::new(std::mem::take(buf)))
                    .with_guessed_format()?;
                let format = reader.format().context("unknown image format")?;
                let mut limits = image::Limits::default();
                limits.max_alloc = Some(*remaining as u64);
                let mut frames = Vec::new();
                let mut durations = Vec::new();
                for frame in crate::glyphcache::image_frames(reader, format, limits)? {
                    let frame = frame?;
                    ensure!(
                        frame.buffer().dimensions() == (width, height)
                            && frame.buffer().len() == bytes,
                        "unexpected image frame size"
                    );
                    *remaining = remaining
                        .checked_sub(bytes)
                        .context("image exceeds scene budget")?;
                    durations.push(frame.delay().into());
                    frames.push(frame.into_buffer().into_raw());
                }
                ensure!(!frames.is_empty(), "missing first image frame");
                *raw = if frames.len() == 1 {
                    ImageDataType::new_single_frame(width, height, frames.pop().unwrap())
                } else {
                    let hashes = frames
                        .iter()
                        .map(|f| ImageDataType::hash_bytes(f))
                        .collect();
                    ImageDataType::AnimRgba8 {
                        width,
                        height,
                        frames,
                        durations,
                        hashes,
                    }
                };
            }
            ImageDataType::Rgba8 { data, hash, .. } => {
                ensure!(
                    data.len() == bytes && ImageDataType::hash_bytes(data) == *hash,
                    "invalid image pixels"
                );
                *remaining -= bytes;
            }
            ImageDataType::AnimRgba8 {
                frames,
                durations,
                hashes,
                ..
            } => {
                ensure!(
                    !frames.is_empty()
                        && frames.len() == durations.len()
                        && frames.len() == hashes.len(),
                    "missing animation frames"
                );
                for (frame, digest) in frames.iter().zip(hashes) {
                    ensure!(
                        frame.len() == bytes && ImageDataType::hash_bytes(frame) == *digest,
                        "invalid animation pixels"
                    );
                    *remaining = remaining
                        .checked_sub(bytes)
                        .context("animation exceeds scene budget")?;
                }
            }
            ImageDataType::EncodedLease(_) => unreachable!(),
        }
    }
    Ok(image)
}

impl SceneUpdate {
    pub(crate) fn acknowledged(self, source: &WindowScene) -> WindowScene {
        let mut accepted = source.clone();
        accepted.image_versions = self.scene.image_versions;
        accepted
    }
    pub(crate) fn apply(
        self,
        previous: Option<(u64, &WindowScene)>,
    ) -> anyhow::Result<WindowScene> {
        use termwiz::image::ImageCell;
        let Self {
            previous: base,
            reuse_panel,
            reuse_effect,
            reuse_tabs,
            backgrounds,
            mut scene,
            rows,
            images,
        } = self;
        ensure!(rows.len() == scene.panes.len(), "pane count mismatch");
        let mut shared = BTreeMap::new();
        let mut remaining = crate::engine_protocol::BODY_BYTES;
        for (id, (content_hash, data)) in images {
            ensure!(
                id == revision(&data, content_hash),
                "image revision mismatch"
            );
            shared.insert(id, resolve_image(data, content_hash, &mut remaining)?);
        }
        let prev = match base {
            None => None,
            Some(serial) => Some(
                previous
                    .filter(|(n, _)| *n == serial)
                    .context("missing scene base")?
                    .1,
            ),
        };
        if reuse_panel {
            ensure!(scene.panel.is_none(), "unexpected panel data");
            scene.panel = Some(
                prev.filter(|old| old.modal_revision == scene.modal_revision)
                    .and_then(|old| old.panel.clone())
                    .context("missing panel base")?,
            );
        }
        if reuse_effect {
            ensure!(scene.effect.is_none(), "duplicate postprocess source");
            scene.effect = Some(
                prev.and_then(|old| old.effect.clone())
                    .context("missing shader base")?,
            );
        }
        if reuse_tabs {
            ensure!(
                scene.tabs == TabBarState::default(),
                "unexpected tab bar data"
            );
            scene.tabs = prev.context("no previous tab bar")?.tabs.clone();
        }
        for id in backgrounds.iter().chain(scene.image_versions.values()) {
            if let std::collections::btree_map::Entry::Vacant(entry) = shared.entry(*id) {
                let old = prev
                    .and_then(|old| old.resolved_images.get(id))
                    .context("missing image base")?;
                remaining = remaining
                    .checked_sub(old.len())
                    .context("retained images exceed scene budget")?;
                entry.insert(Arc::clone(old));
            }
        }
        scene.backgrounds = backgrounds
            .iter()
            .map(|key| Arc::clone(&shared[key]))
            .collect();
        for (pane, patch) in scene.panes.iter_mut().zip(rows) {
            ensure!(pane.lines.is_empty(), "unexpected unencoded rows");
            let top = pane.first();
            let old = prev.and_then(|s| s.previous_pane(pane));
            let (changed, cells) = patch.extract_data();
            let mut map = BTreeMap::new();
            for (row, line) in changed {
                ensure!(map.insert(row, line).is_none(), "duplicate visible row");
            }
            for cell in cells {
                let line = map.get_mut(&cell.line_idx).context("foreign image row")?;
                let target = line
                    .cells_mut_for_attr_changes_only()
                    .get_mut(cell.cell_idx)
                    .context("bad image column")?;
                let source = (pane.id, cell.image_id, cell.placement_id, cell.data_hash);
                let key = scene
                    .image_versions
                    .get(&source)
                    .context("unidentified image cell")?;
                let data = shared.get(key).context("image not included")?;
                target
                    .attrs_mut()
                    .restore_image(Box::new(ImageCell::with_z_index(
                        cell.top_left,
                        cell.bottom_right,
                        data.clone(),
                        cell.z_index,
                        cell.padding_left,
                        cell.padding_top,
                        cell.padding_right,
                        cell.padding_bottom,
                        cell.image_id,
                        cell.placement_id,
                    )));
            }
            for i in 0..pane.dimensions.viewport_rows {
                let row = top.checked_add(i as isize).context("row overflow")?;
                let line = map
                    .remove(&row)
                    .or_else(|| old?.row(row).cloned())
                    .context("visible row missing")?;
                pane.lines.push(line);
            }
            ensure!(map.is_empty(), "rows outside viewport");
        }
        scene.resolved_images = shared;
        scene.validate()?;
        Ok(scene)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn window_overrides_and_process_drawing_defaults_travel_separately() {
        let mut process = Config::default();
        process.freetype_render_target = Some(config::FreeTypeLoadTarget::Normal);
        process.animation_fps = 37;
        process.custom_block_glyphs = true;
        process.ignore_svg_fonts = false;
        let mut local = process.clone();
        local.freetype_render_target = Some(config::FreeTypeLoadTarget::Mono);
        local.animation_fps = 53;
        local.custom_block_glyphs = false;
        local.ignore_svg_fonts = true;
        local.search_font_dirs_for_fallback = !Config::default().search_font_dirs_for_fallback;
        local.sort_fallback_fonts_by_coverage = !Config::default().sort_fallback_fonts_by_coverage;
        local.use_cap_height_to_scale_fallback_fonts =
            !Config::default().use_cap_height_to_scale_fallback_fonts;
        local.show_tab_index_in_tab_bar = false;
        local.tab_and_split_indices_are_zero_based = true;
        local.shape_cache_size = 601;
        local.line_state_cache_size = 602;
        local.line_quad_cache_size = 603;
        local.line_to_ele_shape_cache_size = 604;
        local.glyph_cache_image_cache_size = 605;
        local.max_fps = 44;
        let mut scene = WindowScene::example();
        scene.appearance = Appearance::capture(&local);
        scene.defaults = DrawingDefaults::capture(&process);
        scene.leader_until = Some(Duration::from_secs(5));
        let restored = scene.update(None).unwrap().apply(None).unwrap();
        let global = restored.defaults.resolve().unwrap();
        let actual = restored.appearance.resolve().unwrap();
        assert_eq!(
            global.freetype_render_target,
            process.freetype_render_target
        );
        assert_eq!(global.animation_fps, 37);
        assert!(global.custom_block_glyphs);
        assert!(!global.ignore_svg_fonts);
        assert_eq!(actual.freetype_render_target, local.freetype_render_target);
        assert!(!actual.custom_block_glyphs);
        assert!(actual.ignore_svg_fonts);
        assert_eq!(
            actual.search_font_dirs_for_fallback,
            local.search_font_dirs_for_fallback
        );
        assert_eq!(
            actual.sort_fallback_fonts_by_coverage,
            local.sort_fallback_fonts_by_coverage
        );
        assert_eq!(
            actual.use_cap_height_to_scale_fallback_fonts,
            local.use_cap_height_to_scale_fallback_fonts
        );
        assert!(!actual.show_tab_index_in_tab_bar);
        assert!(actual.tab_and_split_indices_are_zero_based);
        assert_eq!(actual.shape_cache_size, 601);
        assert_eq!(actual.line_state_cache_size, 602);
        assert_eq!(actual.line_quad_cache_size, 603);
        assert_eq!(actual.line_to_ele_shape_cache_size, 604);
        assert_eq!(actual.glyph_cache_image_cache_size, 605);
        assert_eq!(actual.max_fps, 44);
        assert_eq!(actual.animation_fps, 53);
        assert_eq!(restored.leader_until, scene.leader_until);
    }

    fn image_update(data: termwiz::image::ImageDataType) -> SceneUpdate {
        use termwiz::image::{ImageCell, ImageData, TextureCoordinate};
        let mut scene = WindowScene::example();
        let first = &mut scene.panes[0].lines[0].cells_mut_for_attr_changes_only()[0];
        first.attrs_mut().attach_image(Box::new(ImageCell::new(
            TextureCoordinate::new_f32(0., 0.),
            TextureCoordinate::new_f32(1., 1.),
            Arc::new(ImageData::with_data(data)),
        )));
        let mut packet = Vec::new();
        crate::engine_protocol::write_body(&mut packet, &scene.update(None).unwrap()).unwrap();
        crate::engine_protocol::read_body(&mut &packet[..]).unwrap()
    }

    #[test]
    fn encoded_image_has_real_pixels_before_the_first_paint() {
        use image::ImageEncoder;
        use termwiz::image::ImageDataType;
        let mut bytes = Vec::new();
        let rgba = [240, 30, 60, 255, 20, 60, 240, 127];
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(&rgba, 2, 1, image::ExtendedColorType::Rgba8)
            .unwrap();
        let digest = ImageDataType::hash_bytes(&bytes);
        let mut scene = image_update(ImageDataType::EncodedFile(bytes))
            .apply(None)
            .unwrap();
        let cell = &scene.panes[0].lines[0].cells_mut_for_attr_changes_only()[0];
        let images = cell.attrs().images().unwrap();
        let data = images[0].image_data();
        assert_eq!(data.hash(), digest);
        assert!(
            matches!(&*data.data(),ImageDataType::Rgba8{width:2,height:1,data,..} if data==&rgba)
        );
    }

    #[test]
    fn animation_uses_correct_frames_and_a_shared_decoding_budget() {
        use termwiz::image::ImageDataType;
        let mut bytes = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
            for value in [[255, 0, 0, 255], [0, 255, 0, 255]] {
                encoder
                    .encode_frame(image::Frame::from_parts(
                        image::RgbaImage::from_pixel(1, 1, image::Rgba(value)),
                        0,
                        0,
                        image::Delay::from_numer_denom_ms(100, 1),
                    ))
                    .unwrap();
            }
        }
        let data = ImageDataType::EncodedFile(bytes);
        let hash = data.compute_hash();
        let mut remaining = crate::engine_protocol::BODY_BYTES;
        let image = resolve_image(data.clone(), hash, &mut remaining).unwrap();
        assert_eq!(remaining, crate::engine_protocol::BODY_BYTES - 8);
        match &*image.data() {
            ImageDataType::AnimRgba8 {
                frames, durations, ..
            } => {
                assert_eq!(
                    frames,
                    [vec![255, 0, 0, 255], vec![0, 255, 0, 255]].as_slice()
                );
                assert_eq!(
                    durations,
                    [std::time::Duration::from_millis(100); 2].as_slice()
                );
            }
            _ => panic!("animation lost its frames"),
        }
        let mut short = 7;
        assert!(resolve_image(data, hash, &mut short).is_err());
    }

    #[test]
    fn corrupt_image_cannot_turn_into_a_ready_placeholder() {
        let update = image_update(termwiz::image::ImageDataType::EncodedFile(vec![1, 2, 3]));
        assert!(update.apply(None).is_err());
    }

    #[test]
    fn incomplete_pixel_buffer_is_rejected_before_upload() {
        use termwiz::image::ImageDataType;
        let data = vec![4, 5, 6, 7];
        let update = image_update(ImageDataType::Rgba8 {
            width: 2,
            height: 2,
            hash: ImageDataType::hash_bytes(&data),
            data,
        });
        assert!(update.apply(None).is_err());
    }

    #[test]
    fn only_the_current_shader_is_sent_and_its_clock_survives_a_delta() {
        let mut first = WindowScene::example();
        first.effect = Some(Effect::Window("first".into()));
        let mut current = first.clone();
        current.age = Duration::from_secs(81);
        let update = current.update(Some((7, &first))).unwrap();
        assert!(update.reuse_effect && update.scene.effect.is_none());
        let restored = update.apply(Some((7, &first))).unwrap();
        assert_eq!(restored.age, current.age);
        assert_eq!(restored.effect, first.effect);
        current.effect = Some(Effect::Window("replacement".into()));
        assert!(!first.same_interaction(&current));
        assert!(!current.update(Some((7, &first))).unwrap().reuse_effect);
        current.effect = None;
        let mut disabled = current.update(Some((7, &first))).unwrap();
        assert!(!disabled.reuse_effect && disabled.scene.effect.is_none());
        disabled.reuse_effect = true;
        assert!(disabled.apply(Some((7, &current))).is_err());
    }

    #[test]
    fn a_queued_click_keeps_the_original_link_even_when_the_label_is_reused() {
        let linked = |text: &str, uri: &str| {
            let mut line = Line::from_text(text, &Default::default(), 1, None);
            line.cells_mut_for_attr_changes_only()[0]
                .attrs_mut()
                .set_hyperlink(Some(Arc::new(termwiz::hyperlink::Hyperlink::new(uri))));
            line
        };
        let old = linked("ab", "https://example.invalid/first");
        let target = PointerCell {
            index: 0,
            column: 0,
            row: 0,
            reporting: false,
        };
        assert!(same_cell(
            &old,
            &linked("ac", "https://example.invalid/first"),
            target
        ));
        assert!(!same_cell(
            &old,
            &linked("ab", "https://example.invalid/second"),
            target
        ));
        assert!(!same_cell(
            &old,
            &linked("zb", "https://example.invalid/first"),
            target
        ));
    }

    #[test]
    fn cursor_input_mode_survives_a_row_delta() {
        let scene = WindowScene::example();
        let mut current = scene.clone();
        current.panes[0].password = true;
        let delta = current.update(Some((4, &scene))).unwrap();
        let restored = delta.apply(Some((4, &scene))).unwrap();
        let pane = restored.panes.into_iter().next().unwrap().positioned().pane;
        assert_eq!(pane.password_input(), Some(true));
    }

    #[test]
    fn scene_round_trip_preserves_link_targets_and_inline_images() {
        use termwiz::image::{ImageCell, ImageData, ImageDataType, TextureCoordinate};
        let mut scene = WindowScene::example();
        let row = &mut scene.panes[0].lines[0];
        let link = Arc::new(termwiz::hyperlink::Hyperlink::new(
            "https://example.invalid/target",
        ));
        let data = Arc::new(ImageData::with_data(ImageDataType::new_single_frame(
            1,
            1,
            vec![128, 0, 255, 255],
        )));
        let cell = &mut row.cells_mut_for_attr_changes_only()[0];
        cell.attrs_mut().set_hyperlink(Some(link.clone()));
        let image = ImageCell::with_z_index(
            TextureCoordinate::new_f32(0., 0.),
            TextureCoordinate::new_f32(1., 1.),
            data.clone(),
            0,
            0,
            0,
            0,
            0,
            None,
            None,
        );
        cell.attrs_mut().attach_image(Box::new(image));
        let delta = scene.update(None).unwrap();
        let mut encoded = Vec::new();
        crate::engine_protocol::write_body(&mut encoded, &delta).unwrap();
        let packet: SceneUpdate = crate::engine_protocol::read_body(&mut &encoded[..]).unwrap();
        let mut seen = packet.apply(None).unwrap();
        let attrs = seen.panes[0].lines[0].cells_mut_for_attr_changes_only()[0].attrs();
        assert_eq!(attrs.hyperlink(), Some(&link));
        assert_eq!(attrs.images().unwrap()[0].image_data().hash(), data.hash());
        let mut missing = scene.update(None).unwrap();
        missing.images.clear();
        assert!(missing.apply(None).is_err());
    }

    #[test]
    fn a_worker_cannot_post_font_notifications() {
        let mut config = Config::default_config();
        config.warn_about_missing_glyphs = true;
        let worker = Appearance::capture(&config).resolve_config().unwrap();
        assert!(!worker.warn_about_missing_glyphs);
        assert!(config.warn_about_missing_glyphs);
    }

    #[test]
    fn per_window_tab_rows_are_part_of_the_frame_identity() {
        let mut current = WindowScene::example();
        current.tab_rows = 3;
        let mut candidate = current.clone();
        candidate.tab_rows = 2;
        assert!(!current.same_interaction(&candidate));
        let next = candidate
            .update(Some((3, &current)))
            .unwrap()
            .apply(Some((3, &current)))
            .unwrap();
        assert_eq!(next.tab_rows, 2);
        candidate.tab_rows = 0;
        assert!(candidate.validate().is_err());
    }

    #[test]
    fn a_scrolled_preview_preserves_its_row_and_input_policy() {
        use super::super::tabgrouppopup::{PopupInitialScroll, TabGroupPopup};
        let popup =
            TabGroupPopup::new(2, Some(6), Some(4)).with_initial_scroll(PopupInitialScroll::Bottom);
        let mut first = WindowScene::example();
        first.panel = Some(Panel::Group(popup.presentation()));
        assert_eq!(popup.resolve_scroll_row(4, None, 2), 4);
        let mut scrolled = first.clone();
        scrolled.panel = Some(Panel::Group(popup.presentation()));
        assert!(!first.same_interaction(&scrolled));
        let mut next = scrolled.clone();
        next.panel = Some(Panel::Group(popup.with_unfocused_pane(true).presentation()));
        assert!(!scrolled.same_interaction(&next));
        let mut bytes = vec![];
        crate::engine_protocol::write_body(&mut bytes, &next.update(None).unwrap()).unwrap();
        let packet: SceneUpdate = crate::engine_protocol::read_body(&mut &bytes[..]).unwrap();
        assert_eq!(packet.apply(None).unwrap().panel, next.panel);
    }

    #[test]
    fn changing_a_group_marker_or_hint_owner_invalidates_the_image() {
        let mut first = WindowScene::example();
        let popup = |marked| {
            Panel::Group(
                super::super::tabgrouppopup::TabGroupPopup::new(8, Some(marked), Some(3))
                    .presentation(),
            )
        };
        first.panel = Some(popup(8));
        let mut other = first.clone();
        other.panel = Some(popup(9));
        assert!(!first.same_interaction(&other));
        first.panel = Some(Panel::GroupHints(Some(3)));
        other.panel = Some(Panel::GroupHints(Some(4)));
        assert!(!first.same_interaction(&other));
        let mut cfg = Config::default_config();
        cfg.quick_select_alphabet = "xyz".to_owned();
        cfg.resolved_palette.quick_select_label_fg = Some(config::ColorSpec::Default);
        let copied = Appearance::capture(&cfg).resolve_config().unwrap();
        assert_eq!(cfg.quick_select_alphabet, copied.quick_select_alphabet);
        assert_eq!(
            cfg.resolved_palette.quick_select_label_fg,
            copied.resolved_palette.quick_select_label_fg
        );
    }

    #[test]
    fn the_active_group_member_and_style_are_part_of_a_scene() {
        let first = WindowScene::example();
        let mut second = first.clone();
        second.tabs.active_member_index = Some(1);
        assert!(!first.same_interaction(&second));
        let mut cfg = Config::default_config();
        cfg.fancy_tab_bar_style.active_tab_title_background = false;
        let copied = Appearance::capture(&cfg).resolve_config().unwrap();
        assert_eq!(cfg.fancy_tab_bar_style, copied.fancy_tab_bar_style);
    }

    #[test]
    fn linked_labels_carry_only_their_visible_runs() {
        let initial = WindowScene::example();
        let mut marked = initial.clone();
        let pane = &mut marked.panes[0];
        let first = pane.first();
        let cols = pane.dimensions.cols;
        let target = crate::text_targets::TextTarget {
            text: "copy-the-destination".into(),
            cells: vec![(first - 1, 0..5), (first, 1..cols + 1), (first + 1, 6..9)],
        };
        pane.highlight = Some(target.visible_cells(first..first + 2, cols));
        assert_eq!(
            pane.highlight.as_deref(),
            Some([(first, 1..cols), (first + 1, 6..9)].as_slice())
        );
        marked.validate().unwrap();
        assert!(!initial.same_interaction(&marked));
        let mut encoded = Vec::new();
        crate::engine_protocol::write_body(
            &mut encoded,
            &marked.update(Some((1, &initial))).unwrap(),
        )
        .unwrap();
        assert!(!encoded
            .windows(target.text.len())
            .any(|s| s == target.text.as_bytes()));
        let packet: SceneUpdate = crate::engine_protocol::read_body(&mut &encoded[..]).unwrap();
        let copy = packet.apply(Some((1, &initial))).unwrap();
        assert_eq!(copy.panes[0].highlight, marked.panes[0].highlight);
        for bad in [
            vec![(first - 1, 0..1)],
            vec![(first, 0..cols + 1)],
            vec![(first, 0..0)],
            vec![(first, 0..1), (first, 1..2)],
        ] {
            marked.panes[0].highlight = Some(bad);
            assert!(marked.validate().is_err());
        }
    }

    #[test]
    fn panel_colors_retain_fractional_channels() {
        let cfg = Config::default_config();
        let restored = Appearance::capture(&cfg).resolve_config().unwrap();
        let expected = [
            cfg.command_palette_fg_color,
            cfg.char_select_fg_color,
            cfg.pane_select_fg_color,
            cfg.pane_select_bg_color,
        ];
        let got = [
            restored.command_palette_fg_color,
            restored.char_select_fg_color,
            restored.pane_select_fg_color,
            restored.pane_select_bg_color,
        ];
        assert_eq!(
            expected.map(config::SrgbaTuple::from),
            got.map(config::SrgbaTuple::from)
        );
    }

    #[test]
    fn a_panel_reference_belongs_to_the_acknowledged_opening() {
        let panel = |label: &str| {
            Panel::Panes(
                serde_json::from_value(serde_json::json!({
                    "labels": [label], "targets": [3], "show_pane_ids": false
                }))
                .unwrap(),
            )
        };
        let mut prior = WindowScene::example();
        prior.panel = Some(panel("left"));
        let delta = |scene: &WindowScene| scene.update(Some((5, &prior))).unwrap();
        let same = delta(&prior);
        assert!(same.scene.panel.is_none());
        let mut encoded = Vec::new();
        crate::engine_protocol::write_body(&mut encoded, &same).unwrap();
        let next: SceneUpdate = crate::engine_protocol::read_body(&mut &encoded[..]).unwrap();
        assert_eq!(next.apply(Some((5, &prior))).unwrap().panel, prior.panel);
        assert!(delta(&prior).apply(None).is_err());
        assert!(delta(&prior).apply(Some((6, &prior))).is_err());

        let mut changed = prior.clone();
        changed.modal_revision += 1;
        assert_eq!(delta(&changed).scene.panel, changed.panel);
        assert!(delta(&prior).apply(Some((5, &changed))).is_err());
        changed.modal_revision = prior.modal_revision;
        changed.panel = Some(panel("right"));
        assert_eq!(delta(&changed).scene.panel, changed.panel);
        let mut duplicate = delta(&prior);
        duplicate.scene.panel = changed.panel;
        assert!(duplicate.apply(Some((5, &prior))).is_err());
        changed.panel = None;
        assert!(delta(&changed)
            .apply(Some((5, &prior)))
            .unwrap()
            .panel
            .is_none());
        assert!(delta(&prior).apply(Some((5, &changed))).is_err());
    }

    #[test]
    fn a_reopened_panel_cannot_inherit_a_prepared_frame() {
        let initial = WindowScene::example();
        let mut next = initial.clone();
        assert!(initial.same_interaction(&next));
        next.modal_revision += 1;
        assert!(!initial.same_interaction(&next));
        let update = next.update(Some((6, &initial))).unwrap();
        assert_eq!(
            update.apply(Some((6, &initial))).unwrap().modal_revision,
            next.modal_revision
        );
    }

    #[test]
    fn overlapping_viewports_send_only_new_or_changed_rows() {
        let first = WindowScene::example();
        let mut moved = first.clone();
        let pane = &mut moved.panes[0];
        pane.lines.remove(0);
        pane.lines
            .push(Line::from_text("new", &Default::default(), 1, None));
        pane.viewport = Some(pane.first() + 1);
        pane.dimensions.physical_top += 1;
        pane.dimensions.scrollback_rows += 1;
        let extract = |next: &WindowScene| {
            next.update(Some((2, &first)))
                .unwrap()
                .rows
                .pop()
                .unwrap()
                .extract_data()
                .0
                .len()
        };
        assert_eq!(extract(&moved), 1);
        let restored = moved
            .update(Some((2, &first)))
            .unwrap()
            .apply(Some((2, &first)))
            .unwrap();
        assert_eq!(restored.panes[0].lines, moved.panes[0].lines);
        let mut scrolled = first.clone();
        scrolled.panes[0].dimensions.physical_top += 1;
        scrolled.panes[0].dimensions.scrollback_rows += 1;
        assert_eq!(extract(&scrolled), 0);
    }

    #[test]
    fn edited_image_uses_current_pixels_before_first_display() {
        use termwiz::image::{ImageCell, ImageData, ImageDataType, TextureCoordinate};
        let mut scene = WindowScene::example();
        let data = Arc::new(ImageData::with_data(ImageDataType::new_single_frame(
            1,
            1,
            vec![0, 0, 255, 255],
        )));
        let original_hash = data.hash();
        let first = &mut scene.panes[0].lines[0].cells_mut_for_attr_changes_only()[0];
        first.attrs_mut().attach_image(Box::new(ImageCell::new(
            TextureCoordinate::new_f32(0., 0.),
            TextureCoordinate::new_f32(1., 1.),
            data.clone(),
        )));
        *data.data() = ImageDataType::new_single_frame(1, 1, vec![255, 0, 0, 255]);
        assert_ne!(original_hash, data.data().compute_hash());
        let observed = scene.update(None).unwrap().apply(None).unwrap();
        let cells = observed.panes[0].lines[0]
            .get_cell(0)
            .unwrap()
            .attrs()
            .images()
            .unwrap();
        assert_eq!(cells[0].image_data().hash(), data.data().compute_hash());
    }

    #[test]
    fn identical_destinations_have_separate_hover_regions() {
        use termwiz::hyperlink::Hyperlink;
        let mut scene = WindowScene::example();
        let link = Arc::new(Hyperlink::new("https://example.invalid/item"));
        let another = Arc::new((*link).clone());
        let pane = &mut scene.panes[0];
        for (y, x, target) in [(0, 0, &link), (1, 0, &link), (1, 2, &another)] {
            pane.lines[y].cells_mut_for_attr_changes_only()[x]
                .attrs_mut()
                .set_hyperlink(Some(target.clone()));
        }
        pane.hovered_cells = hovered_cells(&pane.lines, Some(&link));
        assert_eq!(pane.hovered_cells, vec![(0, 0), (1, 0)]);
        let mut seen = scene.update(None).unwrap().apply(None).unwrap();
        let pane = &mut seen.panes[0];
        let mut active = None;
        pane.restore_hover(&mut active).unwrap();
        assert_eq!(
            hovered_cells(&pane.lines, active.as_ref()),
            vec![(0, 0), (1, 0)]
        );
        pane.hovered_cells = vec![(usize::MAX, 0)];
        assert!(pane.restore_hover(&mut active).is_err());
    }

    #[test]
    fn background_bytes_are_scoped_to_an_acknowledged_view() {
        let mut scene = WindowScene::example();
        let image = Arc::new(ImageData::with_data(ImageDataType::new_single_frame(
            2,
            2,
            vec![147; 16],
        )));
        scene.backgrounds.push(image);
        let update = scene.update(None).unwrap();
        assert_eq!(update.images.len(), 1);
        let prior = update.apply(None).unwrap();
        let mut second = scene.update(Some((1, &scene))).unwrap();
        assert!(second.reuse_tabs && second.images.is_empty());
        second.backgrounds.push([0; 32]);
        assert!(second.apply(Some((1, &prior))).is_err());
        let delta = scene.update(Some((1, &scene))).unwrap();
        let restored = delta.apply(Some((1, &prior))).unwrap();
        assert!(Arc::ptr_eq(&prior.backgrounds[0], &restored.backgrounds[0]));
    }

    fn put_image(line: &mut Line, data: Arc<ImageData>) {
        use termwiz::image::{ImageCell, TextureCoordinate};
        line.cells_mut_for_attr_changes_only()[0]
            .attrs_mut()
            .attach_image(Box::new(ImageCell::new(
                TextureCoordinate::new_f32(0., 0.),
                TextureCoordinate::new_f32(1., 1.),
                data,
            )));
    }

    #[test]
    fn image_stacking_survives_full_and_incremental_scenes() {
        let mut scene = WindowScene::example();
        let stack = |scene: &WindowScene| {
            scene.panes[0].lines[0]
                .get_cell(0)
                .unwrap()
                .attrs()
                .images()
                .unwrap()
                .into_iter()
                .map(|im| im.image_data().hash())
                .collect::<Vec<_>>()
        };
        let mut previous = None;
        for (n, red) in [48, 235, 81, 6].iter().copied().enumerate() {
            let pixels = ImageDataType::new_single_frame(1, 1, vec![red, 99, 255, 255]);
            put_image(
                &mut scene.panes[0].lines[0],
                Arc::new(ImageData::with_data(pixels)),
            );
            if n == 0 {
                continue;
            }
            let base = previous.as_ref().map(|p| (n as u64, p));
            let mut packet = Vec::new();
            crate::engine_protocol::write_body(&mut packet, &scene.update(base).unwrap()).unwrap();
            let next: SceneUpdate = crate::engine_protocol::read_body(&mut &packet[..]).unwrap();
            let actual = next.apply(base).unwrap();
            assert_eq!(stack(&actual), stack(&scene));
            previous = Some(actual);
        }
    }

    fn first_image(line: &Line) -> Arc<ImageData> {
        line.get_cell(0).unwrap().attrs().images().unwrap()[0]
            .image_data()
            .clone()
    }

    #[test]
    fn equal_initial_images_can_hold_different_pixels_in_two_panes() {
        let blue = || ImageDataType::new_single_frame(1, 1, vec![0, 0, 255, 255]);
        let red = ImageDataType::new_single_frame(1, 1, vec![255, 0, 0, 255]);
        for edited in [0, 1] {
            let mut scene = WindowScene::example();
            let mut second = scene.panes[0].clone();
            second.id += 1;
            second.active = false;
            second.index += 1;
            scene.panes.push(second);
            for pane in &mut scene.panes {
                put_image(&mut pane.lines[0], Arc::new(ImageData::with_data(blue())));
            }
            *first_image(&scene.panes[edited].lines[0]).data() = red.clone();
            let mut packet = vec![];
            crate::engine_protocol::write_body(&mut packet, &scene.update(None).unwrap()).unwrap();
            let delta: SceneUpdate = crate::engine_protocol::read_body(&mut &packet[..]).unwrap();
            let actual = delta.apply(None).unwrap();
            assert_eq!(
                first_image(&actual.panes[edited].lines[0]).hash(),
                red.compute_hash()
            );
            assert_eq!(
                first_image(&actual.panes[1 - edited].lines[0]).hash(),
                blue().compute_hash()
            );
        }
    }

    #[test]
    fn animation_edits_and_timing_change_the_current_revision() {
        let frame = vec![0, 0, 255, 255];
        let digest = ImageDataType::hash_bytes(&frame);
        let data = ImageDataType::AnimRgba8 {
            width: 1,
            height: 1,
            frames: vec![frame.clone(), frame],
            durations: vec![Duration::from_millis(50); 2],
            hashes: vec![digest; 2],
        };
        let mut scene = WindowScene::example();
        let source = Arc::new(ImageData::with_data(data));
        put_image(&mut scene.panes[0].lines[0], source.clone());
        let first = scene.update(None).unwrap().acknowledged(&scene);
        assert!(scene.update(Some((2, &first))).unwrap().images.is_empty());
        if let ImageDataType::AnimRgba8 { durations, .. } = &mut *source.data() {
            durations[0] += Duration::from_nanos(1);
        }
        let timed = scene.update(Some((2, &first))).unwrap();
        assert_eq!(timed.images.len(), 1);
        let second = timed.acknowledged(&scene);
        if let ImageDataType::AnimRgba8 { frames, hashes, .. } = &mut *source.data() {
            frames[1][0] = 255;
            hashes[1] = ImageDataType::hash_bytes(&frames[1]);
        }
        assert_eq!(scene.update(Some((3, &second))).unwrap().images.len(), 1);
    }

    #[test]
    fn another_slice_reuses_only_an_acknowledged_current_image() {
        let mut source = WindowScene::example();
        let raw = ImageDataType::new_single_frame(1, 1, vec![79, 41, 8, 255]);
        let pic = Arc::new(ImageData::with_data(raw));
        put_image(&mut source.panes[0].lines[0], pic.clone());
        let painted = source.update(None).unwrap().apply(None).unwrap();
        let old = source.update(None).unwrap().acknowledged(&source);
        put_image(&mut source.panes[0].lines[1], pic);
        let next = || source.update(Some((2, &old))).unwrap();
        assert!(next().images.is_empty());
        assert!(next().apply(None).is_err());
        assert!(next().apply(Some((2, &WindowScene::example()))).is_err());
        let after = next().apply(Some((2, &painted))).unwrap();
        assert!(Arc::ptr_eq(
            &first_image(&painted.panes[0].lines[0]),
            &first_image(&after.panes[0].lines[1])
        ));
    }

    #[test]
    fn a_later_edit_invalidates_unchanged_image_cell_ids() {
        use termwiz::image::{ImageCell, TextureCoordinate};
        let mut scene = WindowScene::example();
        let image = Arc::new(ImageData::with_data(ImageDataType::new_single_frame(
            1,
            1,
            vec![0, 0, 255, 255],
        )));
        scene.panes[0].lines[0].cells_mut_for_attr_changes_only()[0]
            .attrs_mut()
            .attach_image(Box::new(ImageCell::new(
                TextureCoordinate::new_f32(0., 0.),
                TextureCoordinate::new_f32(1., 1.),
                image.clone(),
            )));
        let base = scene.update(None).unwrap().acknowledged(&scene);
        assert!(scene.update(Some((1, &base))).unwrap().images.is_empty());
        *image.data() = ImageDataType::new_single_frame(1, 1, vec![255, 0, 0, 255]);
        let delta = scene.update(Some((1, &base))).unwrap();
        assert_eq!(delta.images.len(), 1);
        let new = delta.apply(Some((1, &base))).unwrap();
        let cells = new.panes[0].lines[0]
            .get_cell(0)
            .unwrap()
            .attrs()
            .images()
            .unwrap();
        assert_eq!(cells[0].image_data().hash(), image.data().compute_hash());
    }

    #[test]
    fn only_the_exact_previous_view_can_fill_an_omitted_row() {
        let initial = WindowScene::example();
        let mut changed = initial.clone();
        changed.panes[0].lines[1] = Line::from_text("下一行", &Default::default(), 1, None);
        let delta = || changed.update(Some((3, &initial))).unwrap();
        assert!(delta().apply(None).is_err());
        assert!(delta().apply(Some((4, &initial))).is_err());
        let mut moved = initial.clone();
        moved.panes[0].viewport = Some(1);
        assert!(delta().apply(Some((3, &moved))).is_err());
        let seen = delta().apply(Some((3, &initial))).unwrap();
        assert_eq!(seen.panes[0].lines, changed.panes[0].lines);
        let mut partial = changed.update(None).unwrap();
        partial.rows[0] = Default::default();
        assert!(partial.apply(None).is_err());
    }
}

#[cfg(test)]
#[test]
fn a_second_press_can_follow_an_earlier_activation_in_the_same_layout() {
    let example = WindowScene::example();
    let mut second = example.panes[0].clone();
    second.id += 1;
    second.index += 1;
    second.active = false;
    second.left += second.width + 1;
    let mut panes = vec![example.panes[0].clone().positioned(), second.positioned()];
    let shown = [
        RenderingSource::new(&panes[0], 1),
        RenderingSource::new(&panes[1], 1),
    ];
    let next = Arc::downgrade(&panes[1].pane);
    assert!(!matches_layout(&shown, &panes, None, Some(&next)));
    panes[0].is_active = false;
    panes[1].is_active = true;
    assert!(matches_layout(&shown, &panes, None, Some(&next)));
    assert!(!matches_layout(&shown, &panes, None, None));
    panes[1].left += 1;
    assert!(!matches_layout(&shown, &panes, None, Some(&next)));
}

#[test]
fn a_frame_of_a_sliding_drawer_is_shown_though_the_drawer_went_on() {
    let mut panes = vec![WindowScene::example().panes[0].clone().positioned()];
    let mut shown = [RenderingSource::new(&panes[0], 1)];
    panes[0].width -= 1;
    panes[0].pixel_width -= 7;
    assert!(!matches_layout(&shown, &panes, None, None));
    shown[0].slides = true;
    assert!(matches_layout(&shown, &panes, None, None));
    panes[0].is_active = false;
    assert!(!matches_layout(&shown, &panes, None, None));
}

#[test]
fn focus_can_follow_only_the_split_holding_the_button() {
    let example = WindowScene::example();
    let mut second = example.panes[0].clone();
    second.id += 1;
    second.index += 1;
    second.active = false;
    second.left += second.width + 1;
    let mut panes = vec![
        example.panes[0].clone().positioned(),
        second.clone().positioned(),
    ];
    let active = Arc::downgrade(&panes[0].pane);
    let clicked = Arc::downgrade(&panes[1].pane);
    let shown = [
        RenderingSource::new(&panes[0], 87),
        RenderingSource::new(&panes[1], 54),
    ];
    assert_eq!(shown[1].seqno, 54);
    assert!(matches_layout(&shown, &panes, None, Some(&active)));
    panes[0].is_active = false;
    panes[1].is_active = true;
    assert!(!matches_layout(&shown, &panes, None, None));
    assert!(!matches_layout(&shown, &panes, None, Some(&active)));
    assert!(matches_layout(&shown, &panes, Some(&clicked), None));
    assert!(matches_layout(
        &shown,
        &panes,
        Some(&clicked),
        Some(&active)
    ));
    assert!(!matches_layout(&shown, &panes, Some(&active), None));
    panes[0].width += 1;
    assert!(!matches_layout(&shown, &panes, Some(&clicked), None));
    panes[0].width -= 1;
    let previous = Arc::clone(&panes[1].pane);
    panes[1].pane = second.positioned().pane;
    assert_eq!(panes[1].pane.pane_id(), previous.pane_id());
    assert!(!matches_layout(&shown, &panes, Some(&clicked), None));
    assert!(!matches_layout(
        &shown,
        &panes,
        Some(&Arc::downgrade(&panes[1].pane)),
        None
    ));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PointerCell {
    pub index: usize,
    pub row: usize,
    pub column: usize,
    pub reporting: bool,
}

pub(crate) struct RenderingSource {
    first: StableRowIndex,
    lines: Vec<Line>,
    pub owner: std::sync::Weak<dyn Pane>,
    pub seqno: SequenceNo,
    index: usize,
    active: bool,
    zoomed: bool,
    origin: (usize, usize),
    cells: (usize, usize),
    pixels: (usize, usize),
    // The width of a sliding drawer is another one by the time that a frame
    // with it is ready. Such a frame is shown, and the next one follows it.
    slides: bool,
}

impl RenderingSource {
    fn new(p: &PositionedPane, seqno: SequenceNo) -> Self {
        Self {
            first: 0,
            lines: Vec::new(),
            owner: Arc::downgrade(&p.pane),
            seqno,
            index: p.index,
            active: p.is_active,
            zoomed: p.is_zoomed,
            origin: (p.left, p.top),
            cells: (p.width, p.height),
            pixels: (p.pixel_width, p.pixel_height),
            slides: false,
        }
    }

    pub(crate) fn contains(&self, cell: PointerCell) -> bool {
        self.index == cell.index
    }

    pub(crate) fn still_shown(&self, term: &TermWindow, cell: PointerCell) -> bool {
        let Some(pane) = self.owner.upgrade() else {
            return false;
        };
        let top = term
            .get_viewport(pane.pane_id())
            .unwrap_or_else(|| pane.get_dimensions().physical_top);
        if top != self.first {
            return false;
        }
        let Some(old) = self.lines.get(cell.row) else {
            return false;
        };
        let row = top + cell.row as StableRowIndex;
        pane.apply_hyperlinks(row..row + 1, &term.config.hyperlink_rules);
        let (first, lines) = pane::impl_get_lines_via_with_lines(&*pane, row..row + 1);
        first == row
            && lines
                .first()
                .is_some_and(|current| same_cell(old, current, cell))
    }

    fn same_position(&self, p: &PositionedPane) -> bool {
        self.index == p.index
            && self.zoomed == p.is_zoomed
            && self.origin == (p.left, p.top)
            && (self.slides
                || self.cells == (p.width, p.height)
                    && self.pixels == (p.pixel_width, p.pixel_height))
            && self.owner.ptr_eq(&Arc::downgrade(&p.pane))
    }
}

fn same_cell(before: &Line, now: &Line, cell: PointerCell) -> bool {
    match (before.get_cell(cell.column), now.get_cell(cell.column)) {
        (Some(a), Some(b)) => {
            a.attrs().hyperlink() == b.attrs().hyperlink() && (cell.reporting || a.str() == b.str())
        }
        (None, None) => true,
        _ => false,
    }
}

impl WindowScene {
    // The host already owns these visible rows. Retain them with the
    // displayed layout so a delayed click can check the actual target,
    // even if unrelated output has changed the pane sequence number.
    pub(crate) fn displayed_sources(
        self,
        mut sources: Vec<RenderingSource>,
    ) -> Vec<RenderingSource> {
        for (pane, source) in self.panes.into_iter().zip(&mut sources) {
            source.first = pane.first();
            source.lines = pane.lines;
        }
        sources
    }
}

// A press can move focus before the next frame. Its capture or the next
// event in the same queue must find that exact split active, with every
// displayed pane and bound still in place.
fn matches_layout(
    displayed: &[RenderingSource],
    current: &[PositionedPane],
    captured: Option<&std::sync::Weak<dyn Pane>>,
    queued_active: Option<&std::sync::Weak<dyn Pane>>,
) -> bool {
    if let Some(target) = captured.or(queued_active) {
        if !current
            .iter()
            .any(|p| p.is_active && target.ptr_eq(&Arc::downgrade(&p.pane)))
        {
            return false;
        }
    }
    !current.is_empty()
        && current.len() == displayed.len()
        && displayed.iter().zip(current).all(|(source, p)| {
            source.same_position(p)
                && (source.active == p.is_active || captured.is_some() || queued_active.is_some())
        })
}

impl TermWindow {
    pub(crate) fn rendering_sources(&self) -> Vec<RenderingSource> {
        self.get_panes_to_render()
            .iter()
            .map(|p| self.rendering_source(p, p.pane.get_current_seqno()))
            .collect()
    }

    fn rendering_source(&self, p: &PositionedPane, seqno: SequenceNo) -> RenderingSource {
        RenderingSource {
            slides: self.is_command_drawer_sliding(p.pane.pane_id()),
            ..RenderingSource::new(p, seqno)
        }
    }

    pub(crate) fn same_pane_layout(&self, displayed: &[RenderingSource]) -> bool {
        matches_layout(displayed, &self.get_panes_to_render(), None, None)
    }

    pub(crate) fn accepts_pointer(
        &self,
        displayed: &[RenderingSource],
        event: &window::MouseEvent,
        queued_active: Option<&std::sync::Weak<dyn Pane>>,
    ) -> bool {
        use window::MouseEventKind;
        let continuing = match &event.kind {
            MouseEventKind::Release(button) => self.current_mouse_buttons.contains(button),
            MouseEventKind::Move => !self.current_mouse_buttons.is_empty(),
            _ => false,
        };
        let captured = match &self.current_mouse_capture {
            // A press on the strip made no pane active, so its release does
            // not ask for one that is.
            Some(super::MouseCapture::TerminalPane { owner, .. })
                if continuing && !self.is_strip_pane(owner) =>
            {
                Some(owner)
            }
            _ => None,
        };
        matches_layout(
            displayed,
            &self.get_panes_to_render(),
            captured,
            queued_active,
        )
    }

    // Only live invalidations may run the terminal-side effects of paint.
    // Preparing a replacement image does not count as user activity.
    pub(crate) fn prepare_live_paint(&mut self) {
        if self
            .open_popup_tab()
            .is_some_and(|id| self.tab_bar.folded_group_of(id).is_none())
        {
            self.close_tab_group_popup();
        }
        for pos in self.get_panes_to_render() {
            self.check_for_dirty_lines_and_invalidate_selection(&pos.pane);
            if pos.is_active && self.focused.is_some() && !self.pane_unfocused_by_modal() {
                let in_view = self.pane_in_view(&pos.pane);
                in_view.advise_focus();
                if self.command_overlay_on_top().is_none() {
                    mux::Mux::get().record_focus_for_current_identity(in_view.pane_id());
                }
            }
        }
    }

    pub(crate) fn input_settled(&self) -> bool {
        self.dragging.is_none()
            && self.window_drag_position.is_none()
            && self.current_mouse_capture.is_none()
            && self.current_mouse_buttons.is_empty()
            && self.reported_buttons.is_empty()
            && matches!(self.dead_key_status, DeadKeyStatus::None)
            && self.resizes_pending == 0
            && !self.leader_is_active()
            && !self.get_panes_to_render().iter().any(|pos| {
                pos.pane
                    .downcast_ref::<mux::termwiztermtab::TermWizTerminalPane>()
                    .is_some_and(|pane| pane.has_pending_input())
            })
    }

    pub(crate) fn install_scene(&mut self, layout: FrameLayout, captured: Instant) {
        let finished = Instant::now();
        self.last_frame_duration = layout.paint_time;
        metrics::histogram!("gui.paint.impl").record(layout.paint_time);
        metrics::histogram!("gui.paint.impl.rate").record(1.);
        if let Some(waited) = self.key_to_paint.accepted(captured, finished) {
            metrics::histogram!("gui.key_to_paint").record(waited);
        }
        use window::WindowOps;
        if let Some(window) = self.window.as_ref() {
            window.set_text_cursor_position(layout.caret());
        }
        layout.panel.apply(self);
        self.displayed_tab_ids = self.tab_bar.tab_ids.clone();
        self.install_tab_bar_fit(layout.tab_fit);
        if let Some(layout) = layout.popup {
            layout.apply(self);
        }
        self.remember_group_hints();
        if let Some(frame) = layout.motion {
            if let Ok(state) = frame.restore(self.created) {
                self.shader_inputs.borrow_mut().accept(state);
            }
        }
        self.ui_items = layout.hits;
        *self.has_animation.borrow_mut() = layout
            .next_animation
            .and_then(|d| self.created.checked_add(d));
        self.update_next_frame_time(self.tab_bar.next_progress_frame_due());
        // Capture, rendering and presentation have already used part of
        // this interval. Waiting a full interval here slows every frame.
        self.schedule_animation(captured);
    }
}

impl WindowScene {
    pub(crate) fn current_panel(&self, term: &mut TermWindow) -> bool {
        match &self.panel {
            Some(_) => Panel::capture(term).is_ok_and(|panel| panel == self.panel),
            None => term.get_modal().is_none(),
        }
    }

    pub(crate) fn sequences(&self) -> impl Iterator<Item = SequenceNo> + '_ {
        self.panes.iter().map(|p| p.seqno)
    }

    pub(crate) fn fits(&self, term: &TermWindow) -> bool {
        self.dimensions() == term.dimensions
            && self.modal_revision == term.modal_revision.get()
            && self.terminal == term.terminal_size
            && self.flags == term.window_state.bits()
            && self.focused == term.focused.is_some()
            && self.show_tabs == term.show_tab_bar
            && self.tab_rows == term.effective_tab_bar_rows()
            && self.font_scale == term.fonts.get_font_scale()
    }

    pub(crate) fn same_interaction(&self, other: &Self) -> bool {
        self.appearance == other.appearance
            && self.effect == other.effect
            && self.modal_revision == other.modal_revision
            && self.pointer == other.pointer
            && self.panel == other.panel
            && self.splits == other.splits
            && self.tabs.tab_ids == other.tabs.tab_ids
            && self.tab_rows == other.tab_rows
            && self.tabs.items() == other.tabs.items()
            && self.tabs.active_member_index == other.tabs.active_member_index
            && self.tabs.folded() == other.tabs.folded()
            && self.scroll == other.scroll
            && self.border == other.border
            && self.composing == other.composing
            && self.panes.len() == other.panes.len()
            && self.panes.iter().zip(&other.panes).all(|(a, b)| {
                a.id == b.id
                    // An overlay can change a search count or status row
                    // without advancing its underlying terminal sequence.
                    && (a.seqno!=b.seqno || a.lines==b.lines)
                    && a.index == b.index
                    && a.viewport == b.viewport
                    && a.active == b.active
                    && a.zoomed == b.zoomed
                    && a.selection == b.selection
                    && a.highlight == b.highlight
                    && a.rectangular == b.rectangular
                    && a.width == b.width
                    && a.height == b.height
                    && a.left == b.left
                    && a.top == b.top
            })
    }
}
