use crate::customglyph::*;
use crate::tabbar::{
    format_stub_label, local_expand_window, FoldedTabGroup, StubDirection, TabBarItem, TabEntry,
};
use crate::termwindow::box_model::*;
use crate::termwindow::render::corners::*;

use crate::termwindow::render::window_buttons::window_button_element;
use crate::termwindow::tabgrouppopup;
use crate::termwindow::{UIItem, UIItemType};
use crate::utilsprites::RenderMetrics;
use config::{
    Dimension, DimensionContext, FancyTabBarStyle, TabBarColors, TabMarker, TabShape,
    TabVerticalAlign, TitleBackgroundPaint,
};
use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use termwiz::cell::CellAttributes;
use termwiz::surface::SEQ_ZERO;
use wezterm_font::LoadedFont;
use wezterm_term::color::{ColorAttribute, ColorPalette};
use wezterm_term::Line;
use window::color::LinearRgba;
use window::{IntegratedTitleButtonAlignment, IntegratedTitleButtonStyle};

/// Every tab has a border this wide, painted like its background except
/// for the edge of an inactive tab.
const TAB_BORDER: f32 = 1.;

/// The title as its tab draws it. Each run of a title paints its own
/// background, so a background the tab must not show is cleared from the
/// cells themselves: moved to their text for `Text`, dropped where `shown`
/// is false.
fn paint_title(title: &Line, paint: TitleBackgroundPaint, shown: bool) -> Cow<'_, Line> {
    let has_background = || {
        title
            .visible_cells()
            .any(|cell| cell.attrs().background() != ColorAttribute::Default)
    };
    if (shown && paint == TitleBackgroundPaint::Fill) || !has_background() {
        return Cow::Borrowed(title);
    }
    let mut title = title.clone();
    for cell in title.cells_mut_for_attr_changes_only() {
        let background = cell.attrs().background();
        if background == ColorAttribute::Default {
            continue;
        }
        let attrs = cell.attrs_mut();
        if shown {
            attrs.set_foreground(background);
        }
        attrs.set_background(ColorAttribute::Default);
    }
    Cow::Owned(title)
}

fn pixel_box(p: PixelDimension) -> BoxDimension {
    BoxDimension {
        left: Dimension::Pixels(p.left),
        right: Dimension::Pixels(p.right),
        top: Dimension::Pixels(p.top),
        bottom: Dimension::Pixels(p.bottom),
    }
}

/// The tab geometry `fancy_tab_bar_style` asks for, resolved against the
/// title font once per tab bar build.
struct TabLook {
    style: FancyTabBarStyle,
    is_bottom: bool,
    padding_x: f32,
    padding_y: f32,
    corner_x: f32,
    corner_y: f32,
    /// The border box height of an unmarked tab.
    height: f32,
    marker_width: f32,
    tab_gap_px: f32,
}

impl TabLook {
    fn new(
        style: &FancyTabBarStyle,
        is_bottom: bool,
        width: DimensionContext,
        height: DimensionContext,
    ) -> Self {
        let padding_y = style.tab_padding_y.evaluate_as_pixels(height);
        Self {
            style: style.clone(),
            is_bottom,
            padding_x: style.tab_padding_x.evaluate_as_pixels(width),
            padding_y,
            corner_x: style.tab_corner_size.evaluate_as_pixels(width),
            corner_y: style.tab_corner_size.evaluate_as_pixels(height),
            height: height.pixel_cell + 2. * (padding_y + TAB_BORDER),
            marker_width: style.active_tab_marker_width.evaluate_as_pixels(height),
            tab_gap_px: style.tab_gap.evaluate_as_pixels(width),
        }
    }

    fn vertical_align(&self) -> VerticalAlign {
        match self.style.tab_vertical_align {
            TabVerticalAlign::Middle => VerticalAlign::Middle,
            TabVerticalAlign::TerminalEdge if self.is_bottom => VerticalAlign::Top,
            TabVerticalAlign::TerminalEdge => VerticalAlign::Bottom,
        }
    }

    /// In pixels, so the padding drawn is the padding `marker_split` divides.
    fn padding(&self) -> BoxDimension {
        pixel_box(PixelDimension {
            left: self.padding_x,
            right: self.padding_x,
            top: self.padding_y,
            bottom: self.padding_y,
        })
    }

    fn margin(&self) -> BoxDimension {
        let far_edge = match self.style.tab_vertical_align {
            TabVerticalAlign::TerminalEdge => Dimension::Cells(0.2),
            TabVerticalAlign::Middle => Dimension::Cells(0.),
        };
        BoxDimension {
            left: Dimension::Cells(0.),
            right: self.style.tab_gap,
            top: if self.is_bottom {
                Dimension::Cells(0.)
            } else {
                far_edge
            },
            bottom: if self.is_bottom {
                far_edge
            } else {
                Dimension::Cells(0.)
            },
        }
    }

    /// Margin for a folded tab group: preserves a negative `tab_gap` on
    /// slanted tabs while it fits within the complementary slant cut
    /// (`-corner_x`, leaving zero pixel overlap with the trailing stack), and
    /// clamps deeper negative pulls (or any negative gap on non-slanted tabs)
    /// so the following tab cannot cover the group's trailing layers.
    fn group_margin(&self) -> BoxDimension {
        let mut margin = self.margin();
        match self.style.tab_shape {
            TabShape::Slant => {
                if self.tab_gap_px < -self.corner_x {
                    margin.right = Dimension::Pixels(-self.corner_x);
                }
            }
            _ => {
                if self.tab_gap_px < 0. {
                    margin.right = Dimension::Pixels(1.);
                }
            }
        }
        margin
    }

    /// The corners of a tab whose border box is `height` pixels tall.
    fn corners(&self, active: bool, height: f32) -> Option<Corners> {
        match self.style.tab_shape {
            TabShape::Square => None,
            TabShape::Rounded => {
                let size = self.style.tab_corner_size;
                let round = |poly| SizedPoly {
                    width: size,
                    height: size,
                    poly,
                };
                let near = if active {
                    SizedPoly::none()
                } else {
                    SizedPoly {
                        width: Dimension::Cells(0.),
                        height: Dimension::Cells(0.33),
                        poly: &[],
                    }
                };
                Some(if self.is_bottom {
                    Corners {
                        top_left: near,
                        top_right: near,
                        bottom_left: round(BOTTOM_LEFT_ROUNDED_CORNER),
                        bottom_right: round(BOTTOM_RIGHT_ROUNDED_CORNER),
                    }
                } else {
                    Corners {
                        top_left: round(TOP_LEFT_ROUNDED_CORNER),
                        top_right: round(TOP_RIGHT_ROUNDED_CORNER),
                        bottom_left: near,
                        bottom_right: near,
                    }
                })
            }
            TabShape::Pill => {
                let radius = Dimension::Pixels(height / 2.);
                let round = |poly| SizedPoly {
                    width: radius,
                    height: radius,
                    poly,
                };
                Some(Corners {
                    top_left: round(TOP_LEFT_ROUNDED_CORNER),
                    top_right: round(TOP_RIGHT_ROUNDED_CORNER),
                    bottom_left: round(BOTTOM_LEFT_ROUNDED_CORNER),
                    bottom_right: round(BOTTOM_RIGHT_ROUNDED_CORNER),
                })
            }
            TabShape::Slant => {
                let run = Dimension::Pixels(self.corner_x);
                let cut = |poly| SizedPoly {
                    width: run,
                    height: Dimension::Pixels(height),
                    poly,
                };
                // The background between the cut corners covers the full
                // height only when the uncut corners claim the same width.
                let uncut = SizedPoly {
                    width: run,
                    height: Dimension::Pixels(0.),
                    poly: &[],
                };
                Some(Corners {
                    top_left: cut(TOP_LEFT_SLANT_CORNER),
                    top_right: uncut,
                    bottom_left: uncut,
                    bottom_right: cut(BOTTOM_RIGHT_SLANT_CORNER),
                })
            }
        }
    }

    /// The padding of the marker around the active tab and of the tab
    /// inside it, or None when the tab's colors are its only marker.
    fn marker_split(&self) -> Option<(PixelDimension, PixelDimension)> {
        let w = self.marker_width;
        let outer = match self.style.active_tab_marker {
            TabMarker::Fill => return None,
            TabMarker::TopLine => PixelDimension {
                top: w,
                ..Default::default()
            },
            TabMarker::BottomLine => PixelDimension {
                bottom: w,
                ..Default::default()
            },
            TabMarker::Ring => PixelDimension {
                left: w,
                right: w,
                top: w,
                bottom: w,
            },
        };
        Some((outer, self.inner_of(&outer)))
    }

    /// The tab's own padding inside a marker of width `outer`.
    fn inner_of(&self, outer: &PixelDimension) -> PixelDimension {
        PixelDimension {
            left: (self.padding_x - outer.left).max(0.),
            right: (self.padding_x - outer.right).max(0.),
            top: (self.padding_y - outer.top).max(0.),
            bottom: (self.padding_y - outer.bottom).max(0.),
        }
    }

    /// Puts the active tab inside an element of the marker color that
    /// shows around it on the marker's sides.
    fn mark(&self, tab: Element, font: &Rc<LoadedFont>, color: LinearRgba) -> Element {
        match self.marker_split() {
            Some((outer, inner)) => self.surround(tab, font, color, outer, inner),
            None => tab,
        }
    }

    /// Puts a tab inside a ring of `color`, whatever marker the style gives
    /// the active tab, so it shows in a style whose active tab is marked by
    /// its fill alone.
    fn ring(&self, tab: Element, font: &Rc<LoadedFont>, color: LinearRgba) -> Element {
        let w = self.marker_width.max(2.);
        let outer = PixelDimension {
            left: w,
            right: w,
            top: w,
            bottom: w,
        };
        let inner = self.inner_of(&outer);
        self.surround(tab, font, color, outer, inner)
    }

    fn surround(
        &self,
        mut tab: Element,
        font: &Rc<LoadedFont>,
        color: LinearRgba,
        outer: PixelDimension,
        inner: PixelDimension,
    ) -> Element {
        // One hover region per tab: two would make crossing the marker a
        // hover change, and each hover change rebuilds every tab title.
        let item_type = tab.item_type.take();
        let tab = tab
            .margin(BoxDimension::new(Dimension::Pixels(0.)))
            .padding(pixel_box(inner))
            .border_corners(self.corners(true, self.height - outer.top - outer.bottom))
            .vertical_align(VerticalAlign::Top);
        let mut marked = Element::new(font, ElementContent::Children(vec![tab]))
            .vertical_align(self.vertical_align())
            .margin(self.margin())
            .padding(pixel_box(outer))
            .border_corners(self.corners(true, self.height))
            .colors(ElementColors {
                border: BorderColor::new(color),
                bg: color.into(),
                text: InheritableColor::Inherited,
            });
        marked.item_type = item_type;
        marked
    }

    /// Horizontal padding for an outline shell of `thickness` pixels around a
    /// box of `outer_height` pixels. Slanted edges need enough horizontal
    /// clearance that the inset inner parallelogram clears both angled sides.
    fn outline_pad_x(&self, outer_height: f32, thickness: f32) -> f32 {
        match self.style.tab_shape {
            TabShape::Slant if outer_height > 0. => {
                ((thickness * outer_height.hypot(self.corner_x) + self.corner_x * thickness)
                    / outer_height)
                    .ceil()
                    .max(thickness)
            }
            _ => thickness,
        }
    }

    /// Outer shell padding and inner content padding for a `TAB_BORDER`-thick
    /// outline around a box of height `outer_height` whose unoutlined padding
    /// is `(padding_x, padding_y)` and border is `TAB_BORDER`.
    fn outline_split(
        &self,
        outer_height: f32,
        padding_x: f32,
        padding_y: f32,
    ) -> (PixelDimension, PixelDimension) {
        let pad_x = self.outline_pad_x(outer_height, TAB_BORDER);
        let extra_x = (pad_x - TAB_BORDER).max(0.);
        let outer = PixelDimension {
            left: pad_x,
            right: pad_x,
            top: TAB_BORDER,
            bottom: TAB_BORDER,
        };
        let inner = PixelDimension {
            left: (padding_x - extra_x).max(0.),
            right: (padding_x - extra_x).max(0.),
            top: padding_y,
            bottom: padding_y,
        };
        (outer, inner)
    }

    /// The corners of an inner card inset by `inset` pixels from a box of
    /// height `outer_height`, keeping rounded and pill arcs concentric and
    /// slanted edges parallel to the outer shell.
    fn inset_corners(&self, active: bool, outer_height: f32, inset: f32) -> Option<Corners> {
        let inner_height = (outer_height - 2. * inset).max(0.);
        match self.style.tab_shape {
            TabShape::Square => None,
            TabShape::Pill => self.corners(active, inner_height),
            TabShape::Rounded => {
                let width = Dimension::Pixels((self.corner_x - inset).max(0.));
                let height = Dimension::Pixels((self.corner_y - inset).max(0.));
                let round = |poly| SizedPoly {
                    width,
                    height,
                    poly,
                };
                let near = SizedPoly::none();
                Some(if self.is_bottom {
                    Corners {
                        top_left: near,
                        top_right: near,
                        bottom_left: round(BOTTOM_LEFT_ROUNDED_CORNER),
                        bottom_right: round(BOTTOM_RIGHT_ROUNDED_CORNER),
                    }
                } else {
                    Corners {
                        top_left: round(TOP_LEFT_ROUNDED_CORNER),
                        top_right: round(TOP_RIGHT_ROUNDED_CORNER),
                        bottom_left: near,
                        bottom_right: near,
                    }
                })
            }
            TabShape::Slant => {
                let run = if outer_height > 0. {
                    (self.corner_x * (inner_height / outer_height)).round()
                } else {
                    0.
                };
                let run = Dimension::Pixels(run.max(0.));
                let cut = |poly| SizedPoly {
                    width: run,
                    height: Dimension::Pixels(inner_height),
                    poly,
                };
                let uncut = SizedPoly {
                    width: run,
                    height: Dimension::Pixels(0.),
                    poly: &[],
                };
                Some(Corners {
                    top_left: cut(TOP_LEFT_SLANT_CORNER),
                    top_right: uncut,
                    bottom_left: uncut,
                    bottom_right: cut(BOTTOM_RIGHT_SLANT_CORNER),
                })
            }
        }
    }

    /// Wraps a tab in a `TAB_BORDER`-wide outline shell of `color` matching the
    /// tab's own shape while keeping its outer border-box size unchanged.
    ///
    /// `box_model` paints `border_corners` fill polygons with `colors.border`,
    /// so differentiating `colors.border` from `colors.bg` on a rounded, pill,
    /// or slanted element fills its entire corner quads solid. Nesting an
    /// inset card (whose border matches its fill) inside an outline-colored
    /// shell keeps the outline uniform across every `TabShape`.
    fn outline(&self, mut tab: Element, font: &Rc<LoadedFont>, color: LinearRgba) -> Element {
        let item_type = tab.item_type.take();
        let (outer, inner) = self.outline_split(self.height, self.padding_x, self.padding_y);
        if let InheritableColor::Color(bg) = tab.colors.bg {
            tab.colors.border = BorderColor::new(bg);
        }
        let outer_hover = tab.hover_colors.as_ref().and_then(|hc| match hc.bg {
            InheritableColor::Color(hbg) => Some(ElementColors {
                border: BorderColor::new(hbg),
                bg: hbg.into(),
                text: InheritableColor::Inherited,
            }),
            _ => None,
        });
        if let Some(Dimension::Pixels(max_w)) = tab.max_width {
            tab.max_width = Some(Dimension::Pixels(
                (max_w - outer.left - outer.right).max(0.),
            ));
        }
        let tab = tab
            .margin(BoxDimension::new(Dimension::Pixels(0.)))
            .border(BoxDimension::new(Dimension::Pixels(0.)))
            .padding(pixel_box(inner))
            .border_corners(self.inset_corners(false, self.height, TAB_BORDER))
            .vertical_align(VerticalAlign::Top);
        let mut outlined = Element::new(font, ElementContent::Children(vec![tab]))
            .vertical_align(self.vertical_align())
            .margin(self.margin())
            .padding(pixel_box(outer))
            .border(BoxDimension::new(Dimension::Pixels(0.)))
            .border_corners(self.corners(false, self.height))
            .colors(ElementColors {
                border: BorderColor::new(color),
                bg: color.into(),
                text: InheritableColor::Inherited,
            })
            .hover_colors(outer_hover);
        outlined.item_type = item_type;
        outlined
    }

    /// A folded tab group: its item with layers showing past its trailing
    /// edge, the nearest first, each separated from the card in front by a
    /// narrow bar-colored seam so adjacent cards read distinctly in every tab
    /// shape. The layers take the tab's own corners, so they follow the shape
    /// the style draws.
    fn stack(
        &self,
        mut tab: Element,
        font: &Rc<LoadedFont>,
        active: bool,
        layers: &[LinearRgba],
        seam_color: LinearRgba,
    ) -> Element {
        let item_type = tab.item_type.take();
        let mut stacked = tab.margin(BoxDimension::new(Dimension::Pixels(0.)));
        let corners = self.corners(active, self.height);
        for &color in layers {
            // A narrow spacer wrapper in the bar background carves a crisp
            // seam following the tab's own corners (slant, pill, or square).
            stacked = Element::new(font, ElementContent::Children(vec![stacked]))
                .vertical_align(VerticalAlign::Top)
                .padding(BoxDimension {
                    left: Dimension::Pixels(0.),
                    right: Dimension::Pixels(STACK_SEAM_PX),
                    top: Dimension::Pixels(0.),
                    bottom: Dimension::Pixels(0.),
                })
                .border_corners(corners.clone())
                .colors(ElementColors {
                    border: BorderColor::new(seam_color),
                    bg: seam_color.into(),
                    text: InheritableColor::Inherited,
                });
            stacked = Element::new(font, ElementContent::Children(vec![stacked]))
                .vertical_align(VerticalAlign::Top)
                .padding(BoxDimension {
                    left: Dimension::Pixels(0.),
                    right: Dimension::Cells(STACK_STEP),
                    top: Dimension::Pixels(0.),
                    bottom: Dimension::Pixels(0.),
                })
                .border_corners(corners.clone())
                .colors(ElementColors {
                    border: BorderColor::new(color),
                    bg: color.into(),
                    text: InheritableColor::Inherited,
                });
        }
        stacked = stacked
            .vertical_align(self.vertical_align())
            .margin(self.group_margin());
        stacked.item_type = item_type;
        stacked
    }
}

/// Colors for the two trailing layers of a folded tab group, nearest first.
///
/// `strips` lists the group's status colors in descending priority order, with
/// index 0 matching the primary tint on the front face. When the front face
/// already shows that tint (`face_shows_primary`), the deck starts at
/// `strips[1]` so secondary statuses surface without repeating the primary;
/// when an active style drops title backgrounds (`!face_shows_primary`), the
/// deck starts at `strips[0]` so the primary status stays visible. Always
/// returns two layers (filling remaining slots from `neutral`) so highlighting
/// or activating a folded group never changes its width.
fn deck_layer_colors(
    strips: &[termwiz::color::SrgbaTuple],
    face_shows_primary: bool,
    neutral: [LinearRgba; 2],
) -> [LinearRgba; 2] {
    let shown = if strips.is_empty() {
        &[][..]
    } else if face_shows_primary {
        &strips[1..]
    } else {
        strips
    };
    [
        shown.first().map(|c| c.to_linear()).unwrap_or(neutral[0]),
        shown.get(1).map(|c| c.to_linear()).unwrap_or(neutral[1]),
    ]
}

/// How far each layer of a folded tab group shows past the one in front, in
/// cells of the tab bar font.
const STACK_STEP: f32 = 0.3;

/// Width in pixels of the bar-colored cut seam separating stacked group cards.
const STACK_SEAM_PX: f32 = 2.0;

/// Relative WCAG 2.1 luminance of a linear RGB color (`0.0` black to `1.0` white).
fn relative_luminance(c: LinearRgba) -> f32 {
    (0.2126 * c.0 + 0.7152 * c.1 + 0.0722 * c.2).clamp(0., 1.)
}

/// WCAG 2.1 contrast ratio between two linear RGB colors (`1.0` to `21.0`).
fn contrast_ratio(a: LinearRgba, b: LinearRgba) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

fn lerp_linear(a: LinearRgba, b: LinearRgba, t: f32) -> LinearRgba {
    let t = t.clamp(0., 1.);
    LinearRgba(
        a.0 + (b.0 - a.0) * t,
        a.1 + (b.1 - a.1) * t,
        a.2 + (b.2 - a.2) * t,
        a.3,
    )
}

/// Blends `fg` toward `target` (or toward pure white/black if `target` itself
/// falls short) only as far as needed to reach `min_ratio` contrast against
/// `bg`. Leaves `fg` unchanged when it already meets `min_ratio`.
fn lift_contrast(fg: LinearRgba, bg: LinearRgba, target: LinearRgba, min_ratio: f32) -> LinearRgba {
    if contrast_ratio(fg, bg) >= min_ratio {
        return fg;
    }
    let extreme = if relative_luminance(bg) < 0.2 {
        LinearRgba(1., 1., 1., fg.3)
    } else {
        LinearRgba(0., 0., 0., fg.3)
    };
    let endpoint = if contrast_ratio(target, bg) >= min_ratio {
        target
    } else {
        extreme
    };
    if contrast_ratio(endpoint, bg) < min_ratio {
        return endpoint;
    }
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..16 {
        let mid = (lo + hi) * 0.5;
        if contrast_ratio(lerp_linear(fg, endpoint, mid), bg) >= min_ratio {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    lerp_linear(fg, endpoint, hi)
}

/// Adaptive chrome colors `(popup_bg, popup_border, popup_cell_bg)` for the
/// tab group popup, derived from the active bar background and tab palette so
/// the floating container separates cleanly from both dark and light bars and
/// terminal panes without requiring new config options.
fn popup_chrome_colors(
    bar_bg: LinearRgba,
    colors: &TabBarColors,
) -> (LinearRgba, LinearRgba, LinearRgba) {
    let inactive_fg = colors.inactive_tab().fg_color.to_linear();
    let active_fg = colors.active_tab().fg_color.to_linear();
    let anchor_fg = if contrast_ratio(active_fg, bar_bg) >= contrast_ratio(inactive_fg, bar_bg) {
        active_fg
    } else {
        inactive_fg
    };
    let is_dark = relative_luminance(bar_bg) < 0.2;
    let popup_bg = lift_contrast(bar_bg, bar_bg, anchor_fg, if is_dark { 1.09 } else { 1.07 });
    let popup_cell_bg = lift_contrast(
        popup_bg,
        popup_bg,
        anchor_fg,
        if is_dark { 1.07 } else { 1.06 },
    );
    let hover_bg = colors.inactive_tab_hover().bg_color.to_linear();
    let border_vs_bar = lift_contrast(hover_bg, bar_bg, anchor_fg, 2.8);
    let popup_border = lift_contrast(border_vs_bar, popup_bg, anchor_fg, 2.5);
    (popup_bg, popup_border, popup_cell_bg)
}

/// Foreground color for an inactive tab carrying an explicit background tint:
/// lifts muted inactive text to WCAG AAA (`>= 7.0:1`) against `bg` so colored
/// status fills stay legible without brightening untinted idle tabs.
fn tinted_inactive_fg(bg: LinearRgba, inactive_fg: LinearRgba, hover_fg: LinearRgba) -> LinearRgba {
    lift_contrast(inactive_fg, bg, hover_fg, 7.0)
}

/// Foreground color for an inactive sibling tab inside an open group popup:
/// prefers the brighter hover foreground and floors contrast at `>= 7.0:1`.
fn popup_sibling_fg(bg: LinearRgba, hover_fg: LinearRgba) -> LinearRgba {
    lift_contrast(hover_fg, bg, hover_fg, 7.0)
}

/// Truncates `title` to at most `cells` columns ending in an ellipsis, without
/// splitting a double-width glyph.
fn truncate_line_to_cells(title: &Line, cells: usize) -> Line {
    if title.len() <= cells {
        return title.clone();
    }
    let mut out = title.clone();
    let mut keep = cells.saturating_sub(1);
    if keep > 0
        && out
            .get_cell(keep - 1)
            .map_or(false, |cell| cell.width() > 1)
    {
        keep -= 1;
    }
    let attrs = keep
        .checked_sub(1)
        .and_then(|idx| out.get_cell(idx))
        .or_else(|| out.get_cell(0))
        .map(|cell| cell.attrs().clone())
        .unwrap_or_else(CellAttributes::default);
    out.resize(keep, SEQ_ZERO);
    out.append_line(
        Line::from_text("\u{2026}", &attrs, SEQ_ZERO, None),
        SEQ_ZERO,
    );
    out
}

/// Cool neutral slate palette for folded group chrome (two trailing deck
/// layers and an idle outline on bar-colored looks). Uses cool slate rather
/// than a theme's purple-leaning edge or hover fill so idle folders read
/// clearly against both dark and light bars without mimicking status tints.
fn neutral_group_palette(bar_bg: LinearRgba) -> ([LinearRgba; 2], LinearRgba) {
    let luminance = 0.2126 * bar_bg.0 + 0.7152 * bar_bg.1 + 0.0722 * bar_bg.2;
    if luminance < 0.2 {
        (
            [
                config::RgbaColor::from((0x2A, 0x2E, 0x3E)).to_linear(),
                config::RgbaColor::from((0x1B, 0x1E, 0x29)).to_linear(),
            ],
            config::RgbaColor::from((0x32, 0x37, 0x4A)).to_linear(),
        )
    } else {
        (
            [
                config::RgbaColor::from((0xB8, 0xBE, 0xCB)).to_linear(),
                config::RgbaColor::from((0xCF, 0xD4, 0xDF)).to_linear(),
            ],
            config::RgbaColor::from((0x9B, 0xA3, 0xB5)).to_linear(),
        )
    }
}

/// The default two neutral layers drawn past a folded tab group's trailing
/// edge.
fn stack_layer_colors(_colors: &TabBarColors, bar_bg: LinearRgba) -> [LinearRgba; 2] {
    neutral_group_palette(bar_bg).0
}

/// Outline color for an inactive folded tab group whose front card shares its
/// fill with the bar background (looks such as pills, strip, or statusline,
/// including text-tint mode), so it reads as a container without adding a dark
/// fill box.
fn inactive_group_outline(
    has_title_bg: bool,
    bg: LinearRgba,
    bar_bg: LinearRgba,
    colors: &TabBarColors,
) -> Option<LinearRgba> {
    if !has_title_bg && (bg == bar_bg || bg == colors.background().to_linear()) {
        Some(neutral_group_palette(bar_bg).1)
    } else {
        None
    }
}

impl TabLook {
    /// The corners of the popup a folded group opens, a box `height` pixels
    /// tall: the tab's own shape, on all four corners where a rounded tab
    /// rounds only the two away from the terminal.
    fn popup_corners(&self, height: f32) -> Option<Corners> {
        match self.style.tab_shape {
            TabShape::Rounded => {
                let size = self.style.tab_corner_size;
                let round = |poly| SizedPoly {
                    width: size,
                    height: size,
                    poly,
                };
                Some(Corners {
                    top_left: round(TOP_LEFT_ROUNDED_CORNER),
                    top_right: round(TOP_RIGHT_ROUNDED_CORNER),
                    bottom_left: round(BOTTOM_LEFT_ROUNDED_CORNER),
                    bottom_right: round(BOTTOM_RIGHT_ROUNDED_CORNER),
                })
            }
            _ => self.corners(true, height),
        }
    }

    /// Inset corners for the inner fill of the tab group popup box, matching
    /// `popup_corners` while keeping arcs concentric and slants parallel.
    fn popup_corners_inset(&self, outer_height: f32, inset: f32) -> Option<Corners> {
        match self.style.tab_shape {
            TabShape::Rounded => {
                let width = Dimension::Pixels((self.corner_x - inset).max(0.));
                let height = Dimension::Pixels((self.corner_y - inset).max(0.));
                let round = |poly| SizedPoly {
                    width,
                    height,
                    poly,
                };
                Some(Corners {
                    top_left: round(TOP_LEFT_ROUNDED_CORNER),
                    top_right: round(TOP_RIGHT_ROUNDED_CORNER),
                    bottom_left: round(BOTTOM_LEFT_ROUNDED_CORNER),
                    bottom_right: round(BOTTOM_RIGHT_ROUNDED_CORNER),
                })
            }
            _ => self.inset_corners(true, outer_height, inset),
        }
    }

    /// Corner radius or 45-degree chamfer run for a multi-row grid popup.
    /// Caps `Pill` to a comfortable rounded corner instead of half the full
    /// multi-row height, and uses a fixed 45-degree chamfer for `Slant`.
    fn grid_corner_run(&self, cell_height: f32) -> f32 {
        match self.style.tab_shape {
            TabShape::Square => 0.,
            TabShape::Rounded => self.corner_x.min(cell_height * 0.65).floor().max(2.),
            TabShape::Pill => (self.height / 2.).min(cell_height * 0.65).floor().max(4.),
            TabShape::Slant => self.corner_x.min(cell_height * 0.55).round().max(4.),
        }
    }

    /// Outer corners for a multi-row grid popup container.
    fn grid_popup_corners(&self, cell_height: f32) -> Option<Corners> {
        let run = self.grid_corner_run(cell_height);
        if run <= 0.5 {
            return None;
        }
        let dim = Dimension::Pixels(run);
        match self.style.tab_shape {
            TabShape::Square => None,
            TabShape::Rounded | TabShape::Pill => {
                let round = |poly| SizedPoly {
                    width: dim,
                    height: dim,
                    poly,
                };
                Some(Corners {
                    top_left: round(TOP_LEFT_ROUNDED_CORNER),
                    top_right: round(TOP_RIGHT_ROUNDED_CORNER),
                    bottom_left: round(BOTTOM_LEFT_ROUNDED_CORNER),
                    bottom_right: round(BOTTOM_RIGHT_ROUNDED_CORNER),
                })
            }
            TabShape::Slant => {
                let cut = |poly| SizedPoly {
                    width: dim,
                    height: dim,
                    poly,
                };
                // Uncut corners must claim the same width so box_model's center
                // rectangle stops short of the bottom-right chamfer.
                let uncut = SizedPoly {
                    width: dim,
                    height: Dimension::Pixels(0.),
                    poly: &[],
                };
                Some(Corners {
                    top_left: cut(TOP_LEFT_SLANT_CORNER),
                    top_right: uncut,
                    bottom_left: uncut,
                    bottom_right: cut(BOTTOM_RIGHT_SLANT_CORNER),
                })
            }
        }
    }

    /// Inset corners for the inner fill of a multi-row grid popup, keeping
    /// rounded arcs concentric and 45-degree chamfer outlines continuous.
    fn grid_popup_corners_inset(&self, cell_height: f32, inset: f32) -> Option<Corners> {
        let run = self.grid_corner_run(cell_height);
        if run <= 0.5 {
            return None;
        }
        match self.style.tab_shape {
            TabShape::Square => None,
            TabShape::Rounded | TabShape::Pill => {
                let dim = Dimension::Pixels((run - inset).max(0.));
                let round = |poly| SizedPoly {
                    width: dim,
                    height: dim,
                    poly,
                };
                Some(Corners {
                    top_left: round(TOP_LEFT_ROUNDED_CORNER),
                    top_right: round(TOP_RIGHT_ROUNDED_CORNER),
                    bottom_left: round(BOTTOM_LEFT_ROUNDED_CORNER),
                    bottom_right: round(BOTTOM_RIGHT_ROUNDED_CORNER),
                })
            }
            TabShape::Slant => {
                // Parallel 45-degree line inset by `inset` perpendicular pixels
                // has run `r - (2 - sqrt(2)) * inset`; ceiling avoids sub-pixel
                // gaps on nearest-sampled 1px outlines.
                let inner_run = (run - (2. - std::f32::consts::SQRT_2) * inset)
                    .ceil()
                    .max(0.);
                let dim = Dimension::Pixels(inner_run);
                let cut = |poly| SizedPoly {
                    width: dim,
                    height: dim,
                    poly,
                };
                let uncut = SizedPoly {
                    width: dim,
                    height: Dimension::Pixels(0.),
                    poly: &[],
                };
                Some(Corners {
                    top_left: cut(TOP_LEFT_SLANT_CORNER),
                    top_right: uncut,
                    bottom_left: uncut,
                    bottom_right: cut(BOTTOM_RIGHT_SLANT_CORNER),
                })
            }
        }
    }

    /// Corners for an individual tile inside a multi-row grid popup.
    fn grid_cell_corners(&self, cell_height: f32) -> Option<Corners> {
        self.grid_cell_corners_inset(cell_height, 0.)
    }

    /// Concentric inset corners for a grid tile wrapped inside a ring or marker
    /// shell of `inset` pixels.
    fn grid_cell_corners_inset(&self, cell_height: f32, inset: f32) -> Option<Corners> {
        let radius = match self.style.tab_shape {
            TabShape::Pill => (cell_height * 0.3).floor().max(4.),
            TabShape::Rounded => (cell_height * 0.2).floor().max(3.),
            TabShape::Square | TabShape::Slant => return None,
        };
        let dim = Dimension::Pixels((radius - inset).max(0.));
        let round = |poly| SizedPoly {
            width: dim,
            height: dim,
            poly,
        };
        Some(Corners {
            top_left: round(TOP_LEFT_ROUNDED_CORNER),
            top_right: round(TOP_RIGHT_ROUNDED_CORNER),
            bottom_left: round(BOTTOM_LEFT_ROUNDED_CORNER),
            bottom_right: round(BOTTOM_RIGHT_ROUNDED_CORNER),
        })
    }

    /// Wraps a grid tile in a marker or ring shell of `color` matching the
    /// tile's shape while keeping its outer width (`cell_width`) and height
    /// unchanged. Uses a nested shell rather than differing `colors.border` so
    /// rounded corners never fill solid corner quads.
    #[allow(clippy::too_many_arguments)]
    fn surround_grid_cell(
        &self,
        mut cell: Element,
        font: &Rc<LoadedFont>,
        cell_height: f32,
        color: LinearRgba,
        outer: PixelDimension,
        cell_pad_x: f32,
        cell_pad_y: f32,
        cell_width: f32,
    ) -> Element {
        let item_type = cell.item_type.take();
        let margin = cell.margin;
        let inner_pad = PixelDimension {
            left: (cell_pad_x - outer.left).max(0.),
            right: (cell_pad_x - outer.right).max(0.),
            top: (cell_pad_y - outer.top).max(0.),
            bottom: (cell_pad_y - outer.bottom).max(0.),
        };
        let inner_box_w = (cell_width - outer.left - outer.right).max(1.);
        let inner_content_w = (inner_box_w - inner_pad.left - inner_pad.right).max(1.);
        let inset = outer.left.max(outer.right).max(outer.top).max(outer.bottom);
        let cell = cell
            .margin(BoxDimension::new(Dimension::Pixels(0.)))
            .border(BoxDimension::new(Dimension::Pixels(0.)))
            .padding(pixel_box(inner_pad))
            .min_width(Some(Dimension::Pixels(inner_content_w)))
            .max_width(Some(Dimension::Pixels(inner_box_w)))
            .border_corners(self.grid_cell_corners_inset(cell_height, inset))
            .vertical_align(VerticalAlign::Top);
        let mut shell = Element::new(font, ElementContent::Children(vec![cell]))
            .vertical_align(VerticalAlign::Top)
            .margin(margin)
            .padding(pixel_box(outer))
            .border(BoxDimension::new(Dimension::Pixels(0.)))
            .min_width(Some(Dimension::Pixels(inner_box_w)))
            .max_width(Some(Dimension::Pixels(cell_width)))
            .border_corners(self.grid_cell_corners(cell_height))
            .colors(ElementColors {
                border: BorderColor::new(color),
                bg: color.into(),
                text: InheritableColor::Inherited,
            });
        shell.item_type = item_type;
        shell
    }

    /// Applies the style's `active_tab_marker` to an active grid tile without
    /// changing its outer size.
    #[allow(clippy::too_many_arguments)]
    fn mark_grid_cell(
        &self,
        cell: Element,
        font: &Rc<LoadedFont>,
        cell_height: f32,
        color: LinearRgba,
        cell_pad_x: f32,
        cell_pad_y: f32,
        cell_width: f32,
    ) -> Element {
        let w = self.marker_width.max(2.);
        let outer = match self.style.active_tab_marker {
            TabMarker::Fill => return cell,
            TabMarker::TopLine => PixelDimension {
                top: w,
                ..Default::default()
            },
            TabMarker::BottomLine => PixelDimension {
                bottom: w,
                ..Default::default()
            },
            TabMarker::Ring => PixelDimension {
                left: w,
                right: w,
                top: w,
                bottom: w,
            },
        };
        self.surround_grid_cell(
            cell,
            font,
            cell_height,
            color,
            outer,
            cell_pad_x,
            cell_pad_y,
            cell_width,
        )
    }

    /// Horizontal outer border pad, inner tray pad, and total outer height for
    /// an inline-expanded tab group capsule wrapping height-`look.height` items.
    fn local_expand_capsule_geometry(&self) -> (f32, f32, f32) {
        let capsule_height = self.height + 2. * TAB_BORDER;
        let outer_pad_x = self.outline_pad_x(capsule_height, TAB_BORDER);
        let inner_pad_x = match self.style.tab_shape {
            TabShape::Slant | TabShape::Pill => 2.,
            TabShape::Rounded | TabShape::Square => 3.,
        };
        (outer_pad_x, inner_pad_x, capsule_height)
    }

    /// Horizontal padding for a stub or header chip inside an inline-expanded
    /// tab group so its text clears the chip's corner cut in every `TabShape`.
    fn stub_padding_x(&self) -> f32 {
        match self.style.tab_shape {
            TabShape::Slant => self.padding_x.max(self.corner_x + 2.),
            TabShape::Pill => self.padding_x.max(self.height * 0.4),
            TabShape::Rounded => (self.padding_x * 0.65).max(self.corner_x),
            TabShape::Square => (self.padding_x * 0.6).max(4.),
        }
    }

    /// Corners for a stub or header chip inside an inline-expanded tab group.
    fn stub_corners(&self) -> Option<Corners> {
        match self.style.tab_shape {
            TabShape::Slant | TabShape::Pill => self.corners(false, self.height),
            TabShape::Rounded => self.popup_corners(self.height),
            TabShape::Square => None,
        }
    }

    /// Horizontal gap between a stub/cap chip and its adjacent member tab inside
    /// an inline-expanded capsule. On slanted tabs, leaves a slightly wider
    /// parallel diagonal seam than `tab_gap` without dead triangular space; on
    /// other shapes, guarantees a small positive separation.
    fn stub_gap(&self, cell_width: f32) -> f32 {
        match self.style.tab_shape {
            TabShape::Slant => (-self.corner_x + (cell_width * 0.25).max(4.))
                .max(self.tab_gap_px)
                .min(0.),
            _ => self.tab_gap_px.max(3.),
        }
    }
}

/// Maximum group size for which inline local expansion considers showing every
/// member tab without overflow stubs. Larger groups stay bounded to at most a
/// `±2` neighbor window so one folder cannot dominate the bar.
const LOCAL_EXPAND_ALL_MAX_TABS: usize = 5;

/// How many neighbors on each side of the active tab an inline-expanded tab
/// group shows inside its capsule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalExpandChoice {
    /// Show every tab in the group (small groups that fit the row budget).
    All,
    /// Show up to `2 * r + 1` tabs centered on the active tab, collapsing
    /// hidden tabs into clickable left/right overflow stubs.
    Radius(usize),
}

impl LocalExpandChoice {
    pub fn radius(self) -> Option<usize> {
        match self {
            LocalExpandChoice::All => None,
            LocalExpandChoice::Radius(r) => Some(r),
        }
    }
}

/// Worst-case horizontal pixel width of an inline-expanded tab group capsule
/// for `choice` across every reachable active-tab offset, measuring each
/// window's actual hidden left and right sub-ranges so marks are partitioned
/// by side and never counted on both stubs at once.
#[allow(clippy::too_many_arguments)]
fn local_expand_worst_width_with_stubs(
    member_widths: &[f32],
    choice: LocalExpandChoice,
    cap_w: f32,
    chrome_w: f32,
    tab_gap: f32,
    stub_gap: f32,
    mut left_stub_w: impl FnMut(Range<usize>) -> anyhow::Result<f32>,
    mut right_stub_w: impl FnMut(Range<usize>) -> anyhow::Result<f32>,
) -> anyhow::Result<f32> {
    let group_len = member_widths.len();
    if group_len == 0 {
        return Ok(chrome_w);
    }
    let visible = match choice {
        LocalExpandChoice::All => group_len,
        LocalExpandChoice::Radius(r) => r.saturating_mul(2).saturating_add(1).min(group_len),
    };
    let gaps_w = visible.saturating_sub(1) as f32 * tab_gap;
    let mut worst = chrome_w;
    for start in 0..=(group_len - visible) {
        let end = start + visible;
        let tabs_w = member_widths[start..end].iter().sum::<f32>() + gaps_w;
        let ends_w = match (start > 0, end < group_len) {
            (false, false) => 0.,
            (false, true) => cap_w + stub_gap + stub_gap + right_stub_w(end..group_len)?,
            (true, false) => left_stub_w(0..start)? + stub_gap,
            (true, true) => {
                left_stub_w(0..start)? + stub_gap + stub_gap + right_stub_w(end..group_len)?
            }
        };
        worst = worst.max(chrome_w + ends_w + tabs_w);
    }
    Ok(worst)
}

/// Worst-case horizontal pixel width of an inline-expanded tab group capsule
/// for `choice` across every reachable active-tab offset in a group whose
/// members measure `member_widths`. Summing each reachable window's real member
/// widths and matching only the end stubs present at that offset keeps the
/// chosen radius invariant as the active tab steps within the folder without
/// letting one wide outlier tab over-budget every window.
#[allow(dead_code, clippy::too_many_arguments)]
pub fn local_expand_worst_width(
    member_widths: &[f32],
    choice: LocalExpandChoice,
    cap_w: f32,
    left_stub_w: f32,
    right_stub_w: f32,
    chrome_w: f32,
    tab_gap: f32,
    stub_gap: f32,
) -> f32 {
    local_expand_worst_width_with_stubs(
        member_widths,
        choice,
        cap_w,
        chrome_w,
        tab_gap,
        stub_gap,
        |_| Ok(left_stub_w),
        |_| Ok(right_stub_w),
    )
    .unwrap_or(chrome_w)
}

/// Picks the widest stable inline-expand radius that fits inside
/// `available_budget` across every active-tab offset in the group:
/// `All` (when `member_widths.len() <= LOCAL_EXPAND_ALL_MAX_TABS`) ->
/// `Radius(2)` -> `Radius(1)` -> `Radius(0)`, or `None` when not even
/// `Radius(0)` fits and the group has to stay folded.
#[allow(dead_code, clippy::too_many_arguments)]
pub fn plan_local_expand_radius(
    member_widths: &[f32],
    available_budget: f32,
    cap_w: f32,
    left_stub_w: f32,
    right_stub_w: f32,
    chrome_w: f32,
    tab_gap: f32,
    stub_gap: f32,
) -> Option<LocalExpandChoice> {
    let group_len = member_widths.len();
    let fits = |choice: LocalExpandChoice| {
        local_expand_worst_width(
            member_widths,
            choice,
            cap_w,
            left_stub_w,
            right_stub_w,
            chrome_w,
            tab_gap,
            stub_gap,
        ) <= available_budget
    };
    if group_len <= LOCAL_EXPAND_ALL_MAX_TABS && fits(LocalExpandChoice::All) {
        return Some(LocalExpandChoice::All);
    }
    for radius in [2usize, 1] {
        let visible = radius * 2 + 1;
        if visible >= group_len {
            continue;
        }
        if fits(LocalExpandChoice::Radius(radius)) {
            return Some(LocalExpandChoice::Radius(radius));
        }
    }
    fits(LocalExpandChoice::Radius(0)).then_some(LocalExpandChoice::Radius(0))
}

/// Picks the attention tint color for a collapsed stub covering `range`.
/// Prefers the highest-priority marked member in `marks` (ordered by caller
/// priority) that carries an explicit title background color distinct from the
/// bare bar and default inactive tab fill, falling back to the first tinted
/// hidden member in `range`.
fn pick_stub_tint_color(
    titles: &[Line],
    group_start: usize,
    range: &std::ops::Range<usize>,
    marks: &[(usize, &str)],
    palette: &ColorPalette,
    bar_bg: LinearRgba,
    inactive_bg: LinearRgba,
) -> Option<LinearRgba> {
    let color_for = |tab_idx: usize| -> Option<LinearRgba> {
        let offset = tab_idx.checked_sub(group_start)?;
        let title = titles.get(offset)?;
        title
            .visible_cells()
            .find_map(|c| match c.attrs().background() {
                ColorAttribute::Default => None,
                col => {
                    let linear = palette.resolve_bg(col).to_linear();
                    (linear != bar_bg && linear != inactive_bg).then_some(linear)
                }
            })
    };
    for &(tab_idx, _) in marks {
        if range.contains(&tab_idx) {
            if let Some(color) = color_for(tab_idx) {
                return Some(color);
            }
        }
    }
    for tab_idx in range.clone() {
        if let Some(color) = color_for(tab_idx) {
            return Some(color);
        }
    }
    None
}

/// Resolves `(bg, fg, hover_bg, hover_fg)` for an inline-expand stub chip,
/// honoring `TitleBackgroundPaint::Fill` (tints the chip surface) and
/// `TitleBackgroundPaint::Text` (keeps the neutral chip surface and tints text).
fn stub_surface_colors(
    tint: Option<LinearRgba>,
    paint_mode: TitleBackgroundPaint,
    bar_bg: LinearRgba,
    popup_bg: LinearRgba,
    popup_cell_bg: LinearRgba,
    colors: &TabBarColors,
) -> (LinearRgba, LinearRgba, LinearRgba, LinearRgba) {
    let hover_fg = colors.inactive_tab_hover().fg_color.to_linear();
    let neutral_bg = lerp_linear(bar_bg, popup_bg, 0.35);
    let (stub_bg, stub_fg) = match (tint, paint_mode) {
        (Some(bg), TitleBackgroundPaint::Fill) => (bg, popup_sibling_fg(bg, hover_fg)),
        (Some(fg), TitleBackgroundPaint::Text) => {
            (neutral_bg, lift_contrast(fg, neutral_bg, hover_fg, 5.5))
        }
        (None, _) => (
            neutral_bg,
            lift_contrast(
                colors.inactive_tab().fg_color.to_linear(),
                neutral_bg,
                hover_fg,
                5.5,
            ),
        ),
    };
    let hover_bg = match (tint, paint_mode) {
        (Some(bg), TitleBackgroundPaint::Fill) => lift_contrast(bg, bg, hover_fg, 1.15),
        _ => lift_contrast(popup_cell_bg, popup_bg, hover_fg, 1.2),
    };
    let hover_text = match (tint, paint_mode) {
        (Some(fg), TitleBackgroundPaint::Text) => lift_contrast(fg, hover_bg, hover_fg, 7.0),
        (Some(_), TitleBackgroundPaint::Fill) => lift_contrast(hover_fg, hover_bg, hover_fg, 9.0),
        (None, _) => lift_contrast(hover_fg, hover_bg, hover_fg, 8.0),
    };
    (stub_bg, stub_fg, hover_bg, hover_text)
}

/// Builds a clickable stub or folder header chip inside an inline-expanded
/// tab group capsule.
#[allow(clippy::too_many_arguments)]
fn make_local_expand_stub(
    font: &Rc<LoadedFont>,
    look: &TabLook,
    label: String,
    group_idx: usize,
    scroll_to_end: Option<bool>,
    right_gap: f32,
    tint: Option<LinearRgba>,
    paint_mode: TitleBackgroundPaint,
    bar_bg: LinearRgba,
    popup_bg: LinearRgba,
    popup_cell_bg: LinearRgba,
    colors: &TabBarColors,
) -> Element {
    let (stub_bg, stub_fg, hover_bg, hover_text) =
        stub_surface_colors(tint, paint_mode, bar_bg, popup_bg, popup_cell_bg, colors);
    let pad_x = look.stub_padding_x();

    Element::new(font, ElementContent::Text(label))
        .vertical_align(VerticalAlign::Middle)
        .item_type(UIItemType::TabBar(TabBarItem::TabGroupStub {
            group_idx,
            scroll_to_end,
        }))
        .margin(BoxDimension {
            left: Dimension::Pixels(0.),
            right: Dimension::Pixels(right_gap),
            top: Dimension::Pixels(0.),
            bottom: Dimension::Pixels(0.),
        })
        .padding(pixel_box(PixelDimension {
            left: pad_x,
            right: pad_x,
            top: look.padding_y,
            bottom: look.padding_y,
        }))
        .border(BoxDimension::new(Dimension::Pixels(TAB_BORDER)))
        .border_corners(look.stub_corners())
        .colors(ElementColors {
            border: BorderColor::new(stub_bg),
            bg: stub_bg.into(),
            text: stub_fg.into(),
        })
        .hover_colors(Some(ElementColors {
            border: BorderColor::new(hover_bg),
            bg: hover_bg.into(),
            text: hover_text.into(),
        }))
}

/// Computes the tab-bar UI rect that anchors an open `TabGroupPopup`: the
/// folded `TabGroup` when collapsed, or the union bounding box of every UI
/// item belonging to the inline-expanded capsule (its outer frame, stubs, and
/// visible member tabs) so the popup and its pointer always center over the
/// whole folder regardless of which part was clicked.
fn find_group_popup_anchor(
    ui_items: &[UIItem],
    group_idx: usize,
    group_tabs: &std::ops::Range<usize>,
) -> Option<UIItem> {
    if let Some(item) = ui_items.iter().find(|item| {
        matches!(
            item.item_type,
            UIItemType::TabBar(TabBarItem::TabGroup { group_idx: g, .. }) if g == group_idx
        )
    }) {
        return Some(item.clone());
    }
    let mut union: Option<(usize, usize, usize, usize, UIItemType)> = None;
    for item in ui_items {
        let belongs = matches!(
            item.item_type,
            UIItemType::TabBar(TabBarItem::TabGroupStub { group_idx: g, .. }) if g == group_idx
        ) || matches!(
            item.item_type,
            UIItemType::TabBar(TabBarItem::Tab { tab_idx, .. }) if group_tabs.contains(&tab_idx)
        );
        if !belongs {
            continue;
        }
        let x2 = item.x.saturating_add(item.width);
        let y2 = item.y.saturating_add(item.height);
        union = Some(match union {
            None => (item.x, item.y, x2, y2, item.item_type.clone()),
            Some((min_x, min_y, max_x, max_y, ty)) => (
                min_x.min(item.x),
                min_y.min(item.y),
                max_x.max(x2),
                max_y.max(y2),
                ty,
            ),
        });
    }
    union.map(|(min_x, min_y, max_x, max_y, item_type)| UIItem {
        x: min_x,
        y: min_y,
        width: max_x.saturating_sub(min_x),
        height: max_y.saturating_sub(min_y),
        item_type,
    })
}

const X_BUTTON: &[Poly] = &[
    Poly {
        path: &[
            PolyCommand::MoveTo(BlockCoord::One, BlockCoord::Zero),
            PolyCommand::LineTo(BlockCoord::Zero, BlockCoord::One),
        ],
        intensity: BlockAlpha::Full,
        style: PolyStyle::Outline,
    },
    Poly {
        path: &[
            PolyCommand::MoveTo(BlockCoord::Zero, BlockCoord::Zero),
            PolyCommand::LineTo(BlockCoord::One, BlockCoord::One),
        ],
        intensity: BlockAlpha::Full,
        style: PolyStyle::Outline,
    },
];

const PLUS_BUTTON: &[Poly] = &[
    Poly {
        path: &[
            PolyCommand::MoveTo(BlockCoord::Frac(1, 2), BlockCoord::Zero),
            PolyCommand::LineTo(BlockCoord::Frac(1, 2), BlockCoord::One),
        ],
        intensity: BlockAlpha::Full,
        style: PolyStyle::Outline,
    },
    Poly {
        path: &[
            PolyCommand::MoveTo(BlockCoord::Zero, BlockCoord::Frac(1, 2)),
            PolyCommand::LineTo(BlockCoord::One, BlockCoord::Frac(1, 2)),
        ],
        intensity: BlockAlpha::Full,
        style: PolyStyle::Outline,
    },
];

/// How many rows a fit report looks at when it counts the rows the tabs need.
const FIT_ROWS_LIMIT: usize = 8;

/// How the fancy tab bar fitted its tabs into its rows, when `tab_min_width`
/// is set. Lua reads it with `window:tab_bar_fit()`.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_os = "macos", derive(serde::Serialize, serde::Deserialize))]
pub struct TabBarFit {
    /// The rows the tab bar has now.
    pub rows: usize,
    /// The fewest rows that hold every tab with long titles cut to
    /// `tab_min_width`; None when that takes more than FIT_ROWS_LIMIT.
    pub rows_min: Option<usize>,
    /// The fewest rows that hold every tab with every title in full; None
    /// when that takes more than FIT_ROWS_LIMIT.
    pub rows_full: Option<usize>,
    /// The cells a title is cut to now; a shorter title is shown in full.
    pub title_width: usize,
    /// How many items each row holds now, top row first; a folded tab group
    /// is one.
    pub tabs_per_row: Vec<usize>,
}

/// Returns true when the tab bar fit report changed in a way that can affect
/// a config's row-count decision (`rows`, `rows_min`, or item count), or when
/// a fit report first becomes available after invalidation.
pub(crate) fn tab_bar_fit_layout_changed(
    prev: Option<&TabBarFit>,
    next: Option<&TabBarFit>,
) -> bool {
    match (prev, next) {
        (None, Some(_)) => true,
        (Some(a), Some(b)) => {
            let a_items: usize = a.tabs_per_row.iter().sum();
            let b_items: usize = b.tabs_per_row.iter().sum();
            a.rows != b.rows || a.rows_min != b.rows_min || a_items != b_items
        }
        _ => false,
    }
}

/// The tab with its title cut to `cells` cells, the last two being an
/// ellipsis and a space. A title that already fits is returned unchanged. A
/// folded tab group's item is cut by `GroupTitle::fit`, which shortens its
/// label before any of its marks, and only what that cannot fit is cut here.
fn cut_title(item: &TabEntry, cells: usize, folded: &[FoldedTabGroup]) -> TabEntry {
    let mut item = item.clone();
    if let TabBarItem::TabGroup { group_idx, .. } = item.item {
        if let Some(group) = folded.get(group_idx) {
            if item.title.len() > cells {
                let attrs = item
                    .title
                    .get_cell(0)
                    .map(|cell| cell.attrs().clone())
                    .unwrap_or_else(CellAttributes::default);
                item.title = Line::from_text(&group.text.fit(cells), &attrs, SEQ_ZERO, None);
            }
        }
    }
    if item.title.len() > cells {
        let mut keep = cells.saturating_sub(2).max(1);
        // Do not split a double-width character from the cell after it.
        if keep > 1
            && item
                .title
                .get_cell(keep - 1)
                .map_or(false, |cell| cell.width() > 1)
        {
            keep -= 1;
        }
        let attrs = item
            .title
            .get_cell(keep - 1)
            .map(|cell| cell.attrs().clone())
            .unwrap_or_else(CellAttributes::default);
        item.title.resize(keep, SEQ_ZERO);
        item.title.append_line(
            Line::from_text("\u{2026} ", &attrs, SEQ_ZERO, None),
            SEQ_ZERO,
        );
    }
    item
}

// The renderer can place the measured tabs differently without moving
// ownership of live tabs or the row-count policy out of the window.
pub(crate) type TabPlacement = fn(&[f32], &[f32], usize) -> Vec<Range<usize>>;

pub(crate) fn place_tabs(widths: &[f32], caps: &[f32], rows: usize) -> Vec<Range<usize>> {
    fill_rows(widths, caps, rows).0
}

/// Puts the widths into rows in order, each row taking items while they fit
/// its capacity in `caps`, and a row always taking at least one. Returns each
/// row's range and whether every item was placed within `rows` rows; when
/// not, the last row carries the rest.
fn fill_rows(widths: &[f32], caps: &[f32], rows: usize) -> (Vec<Range<usize>>, bool) {
    let mut ranges = Vec::with_capacity(rows);
    let mut next = 0;
    for cap in caps.iter().take(rows) {
        let start = next;
        let mut used = 0.;
        while next < widths.len() && (next == start || used + widths[next] <= *cap) {
            used += widths[next];
            next += 1;
        }
        ranges.push(start..next);
    }
    let fits = next == widths.len();
    if !fits {
        if let Some(last) = ranges.last_mut() {
            last.end = widths.len();
        }
    }
    (ranges, fits)
}

/// Whether placing an expanded group of `width` pixels at `slot` fits every
/// item into `rows` rows and keeps the capsule itself within its row's
/// capacity (`fill_rows` always places at least one item per row, so without
/// the row-capacity check a capsule wider than a whole row would pass when it
/// starts a row on its own).
fn expanded_capsule_fits(
    folded_widths: &[f32],
    slot: usize,
    width: f32,
    caps: &[f32],
    rows: usize,
) -> bool {
    let mut cand = folded_widths.to_vec();
    cand[slot] = width;
    let (ranges, ok) = fill_rows(&cand, caps, rows);
    ok && ranges
        .iter()
        .enumerate()
        .find(|(_, r)| r.contains(&slot))
        .map_or(false, |(row, _)| width <= caps[row])
}

/// The widest cut, in cells and never narrower than `floor`, at which every
/// tab fits in `rows` rows; with it, the fewest rows that hold every tab cut
/// to `floor` and in full. `widths_at(cells)` gives each tab's width with its
/// title cut to that many cells, and `max_len` is the longest title.
fn fit_titles(
    mut widths_at: impl FnMut(usize) -> anyhow::Result<Vec<f32>>,
    caps: &[f32],
    rows: usize,
    floor: usize,
    max_len: usize,
) -> anyhow::Result<(usize, Option<usize>, Option<usize>)> {
    let fits = |widths: &[f32], rows: usize| fill_rows(widths, caps, rows).1;
    let full = widths_at(max_len)?;
    let at_floor = widths_at(floor)?;
    let rows_full = (1..=FIT_ROWS_LIMIT).find(|&n| fits(&full, n));
    let rows_min = (1..=FIT_ROWS_LIMIT).find(|&n| fits(&at_floor, n));
    let title_width = if fits(&full, rows) {
        max_len
    } else if !fits(&at_floor, rows) {
        floor
    } else {
        // Every tab fits at the floor and not in full: close in on the widest
        // cut that still fits. Wider titles never need fewer rows.
        let (mut fits_at, mut too_wide) = (floor, max_len);
        while too_wide - fits_at > 1 {
            let mid = (fits_at + too_wide) / 2;
            if fits(&widths_at(mid)?, rows) {
                fits_at = mid;
            } else {
                too_wide = mid;
            }
        }
        fits_at
    };
    Ok((title_width, rows_min, rows_full))
}

/// `fit_titles` for a bar whose item at `open` is drawn wider than its
/// folded width when it can be: `open_width(cells)` is the narrowest it can
/// be drawn with titles cut to `cells`, or None when it cannot open. It opens
/// when every tab fits in `rows` with it open at some cut, and the titles are
/// then cut for the open bar; otherwise it stays folded and they are cut for
/// the folded bar. The fewest rows are counted as the bar is drawn at each
/// count, open from the fewest rows that hold it open and folded below that,
/// so opening never raises the fewest rows that hold every tab. Returns the
/// cut, the fewest rows that hold every tab and that show every title in
/// full, and whether the item opens.
fn fit_titles_open(
    mut widths_at: impl FnMut(usize) -> anyhow::Result<Vec<f32>>,
    mut open_width: impl FnMut(usize) -> anyhow::Result<Option<f32>>,
    open: Option<usize>,
    caps: &[f32],
    rows: usize,
    floor: usize,
    max_len: usize,
) -> anyhow::Result<(usize, Option<usize>, Option<usize>, bool)> {
    let (folded_width, folded_min, folded_full) =
        fit_titles(&mut widths_at, caps, rows, floor, max_len)?;
    let folded = (folded_width, folded_min, folded_full, false);
    let Some(idx) = open else {
        return Ok(folded);
    };
    if open_width(floor)?.is_none() {
        return Ok(folded);
    }
    let widths_open_at = |cells: usize| -> anyhow::Result<Vec<f32>> {
        let mut widths = widths_at(cells)?;
        if let Some(width) = open_width(cells)? {
            widths[idx] = width;
        }
        Ok(widths)
    };
    let (open_cut, open_min, open_full) = fit_titles(widths_open_at, caps, rows, floor, max_len)?;
    let rows_min = match (folded_min, open_min) {
        (Some(folded), Some(open)) => Some(folded.min(open)),
        (folded, open) => folded.or(open),
    };
    let rows_full = match (folded_full, open_min) {
        (Some(folded), Some(open)) if folded < open => Some(folded),
        (folded, None) => folded,
        _ => open_full,
    };
    if open_min.map_or(false, |open| open <= rows) {
        Ok((open_cut, rows_min, rows_full, true))
    } else {
        Ok((folded_width, rows_min, rows_full, false))
    }
}

/// How far a dimmed tab's title stays from the tab bar's background while
/// tab group hints are shown: enough that the folded groups stand out, not so
/// little that the other titles cannot be read.
const HINT_DIM: f32 = 0.35;

/// The color of a dimmed tab's title: the inactive tabs' text color, moved
/// toward the tab bar's background until `HINT_DIM` of it is left.
fn dim_color(colors: &TabBarColors) -> ColorAttribute {
    let fg: termwiz::color::SrgbaTuple = colors.inactive_tab().fg_color.into();
    let bg: termwiz::color::SrgbaTuple = colors.background().into();
    ColorAttribute::TrueColorWithDefaultFallback(bg.interpolate(fg, HINT_DIM as f64))
}

/// A folded group's title with `hint` where its tab numbers were: its first
/// `prefix_cells` cells, its leading space and numbers (`GroupTitle::prefix`),
/// become ` <hint>: `, the hint in the hint colors. With no numbers to
/// replace (tab numbers turned off) the hint is added and the title grows.
fn hinted_title(
    title: &Line,
    prefix_cells: usize,
    hint: char,
    fg: ColorAttribute,
    bg: ColorAttribute,
) -> Line {
    let lead = title
        .get_cell(0)
        .map(|cell| cell.attrs().clone())
        .unwrap_or_default();
    let mut hint_attrs = lead.clone();
    hint_attrs
        .set_foreground(fg)
        .set_background(bg)
        .set_intensity(termwiz::cell::Intensity::Bold);
    let len = title.len();
    let prefix = prefix_cells.clamp(1, len.max(1));
    let seq = termwiz::surface::SEQ_ZERO;
    let mut line = Line::from_text(" ", &lead, seq, None);
    line.append_line(
        Line::from_text(&hint.to_string(), &hint_attrs, seq, None),
        seq,
    );
    line.append_line(Line::from_text(": ", &lead, seq, None), seq);
    line.append_line(title.columns_as_line(prefix..len), seq);
    line
}

/// A tab's title in `dim`, without the background its own title gives it.
fn dimmed_title(title: &Line, dim: ColorAttribute) -> Line {
    let mut out = title.clone();
    for cell in out.cells_mut_for_attr_changes_only() {
        let attrs = cell.attrs_mut();
        attrs.set_foreground(dim);
        attrs.set_background(ColorAttribute::Default);
    }
    out
}

impl crate::TermWindow {
    pub fn invalidate_fancy_tab_bar(&mut self) {
        self.fancy_tab_bar.take();
    }

    pub(crate) fn tab_bar_fit_is_current(&self) -> bool {
        let Some(fit) = self.tab_bar_fit.as_ref() else {
            return false;
        };
        self.accepts_tab_bar_fit(fit)
    }

    pub(crate) fn accepts_tab_bar_fit(&self, fit: &TabBarFit) -> bool {
        if fit.rows != self.effective_tab_bar_rows() || fit.tabs_per_row.len() != fit.rows {
            return false;
        }
        let Some(fit_items) = fit
            .tabs_per_row
            .iter()
            .try_fold(0usize, |sum, &n| sum.checked_add(n))
        else {
            return false;
        };
        let bar_items = self
            .tab_bar
            .items()
            .iter()
            .filter(|entry| {
                matches!(
                    entry.item,
                    TabBarItem::Tab { .. }
                        | TabBarItem::TabGroup { .. }
                        | TabBarItem::CommandOverlay { .. }
                )
            })
            .count();
        fit_items == bar_items
    }

    /// The tab bar, how it fitted its tabs, and the open tab group popup laid
    /// out against it, if one is open.
    pub fn build_fancy_tab_bar(
        &self,
        palette: &ColorPalette,
    ) -> anyhow::Result<(
        ComputedElement,
        Option<TabBarFit>,
        Option<Vec<ComputedElement>>,
    )> {
        let tab_bar_height = self.tab_bar_pixel_height()?;
        let font = self.fonts.title_font()?;
        let metrics = RenderMetrics::with_font_metrics(&font.metrics());
        let items = self.tab_bar.items();
        let colors = self
            .config
            .colors
            .as_ref()
            .and_then(|c| c.tab_bar.as_ref())
            .cloned()
            .unwrap_or_else(TabBarColors::default);

        let rows = self.effective_tab_bar_rows();
        // One left and one right status bucket per row; only the first is
        // reachable when the bar is a single row.
        let mut row_left_status: Vec<Vec<Element>> = vec![vec![]; rows];
        let mut row_right_status: Vec<Vec<Element>> = vec![vec![]; rows];

        // While the tab group hints are shown, each folded group's item reads
        // its hint where its tab numbers were, at the width its title has
        // without it, and every other tab is dimmed (tab_elem).
        let hinting = self.tab_group_hints_open();
        let hints = if hinting {
            tabgrouppopup::hints(
                &self.config.quick_select_alphabet,
                self.tab_bar.folded().len(),
            )
        } else {
            vec![]
        };
        let (hint_fg, hint_bg) = tabgrouppopup::hint_attributes(&self.config);
        let dim = dim_color(&colors);
        let bar_bg = if self.focused.is_some() {
            self.config.window_frame.active_titlebar_bg
        } else {
            self.config.window_frame.inactive_titlebar_bg
        }
        .to_linear();
        let bar_colors = ElementColors {
            border: BorderColor::default(),
            bg: bar_bg.into(),
            text: if self.focused.is_some() {
                self.config.window_frame.active_titlebar_fg
            } else {
                self.config.window_frame.inactive_titlebar_fg
            }
            .to_linear()
            .into(),
        };
        let width_context = DimensionContext {
            dpi: self.dimensions.dpi as f32,
            pixel_max: self.dimensions.pixel_width as f32,
            pixel_cell: metrics.cell_size.width as f32,
        };
        let height_context = DimensionContext {
            dpi: self.dimensions.dpi as f32,
            pixel_max: self.dimensions.pixel_height as f32,
            pixel_cell: metrics.cell_size.height as f32,
        };
        let style = &self.config.fancy_tab_bar_style;
        let look = TabLook::new(
            style,
            self.config.tab_bar_at_bottom,
            width_context,
            height_context,
        );
        let marker_color = style
            .active_tab_marker_color
            .unwrap_or_else(|| colors.active_tab().fg_color)
            .to_linear();

        let item_to_elem = |item: &TabEntry| -> Element {
            let title = match item.item {
                TabBarItem::Tab { active, .. }
                | TabBarItem::TabGroup { active, .. }
                | TabBarItem::CommandOverlay { active } => paint_title(
                    &item.title,
                    style.title_background_paints,
                    !active || style.active_tab_title_background,
                ),
                _ => Cow::Borrowed(&item.title),
            };
            let element = Element::with_line(&font, &title, palette);

            let bg_color = title
                .get_cell(0)
                .and_then(|c| match c.attrs().background() {
                    ColorAttribute::Default => None,
                    col => Some(palette.resolve_bg(col)),
                });
            let fg_color = title
                .get_cell(0)
                .and_then(|c| match c.attrs().foreground() {
                    ColorAttribute::Default => None,
                    col => Some(palette.resolve_fg(col)),
                });

            let new_tab = colors.new_tab();
            let new_tab_hover = colors.new_tab_hover();
            let active_tab = colors.active_tab();

            match item.item {
                TabBarItem::RightStatus(_)
                | TabBarItem::LeftStatus(_)
                | TabBarItem::None
                | TabBarItem::TabGroupStub { .. } => element
                    .item_type(UIItemType::TabBar(TabBarItem::None))
                    .line_height(Some(style.row_height as f64))
                    .margin(BoxDimension {
                        left: Dimension::Cells(0.),
                        right: Dimension::Cells(0.),
                        top: Dimension::Cells(0.0),
                        bottom: Dimension::Cells(0.),
                    })
                    .padding(BoxDimension {
                        left: Dimension::Cells(0.5),
                        right: Dimension::Cells(0.),
                        top: Dimension::Cells(0.),
                        bottom: Dimension::Cells(0.),
                    })
                    .border(BoxDimension::new(Dimension::Pixels(0.)))
                    .colors(bar_colors.clone()),
                TabBarItem::NewTabButton => Element::new(
                    &font,
                    ElementContent::Poly {
                        line_width: metrics.underline_height.max(2),
                        poly: SizedPoly {
                            poly: PLUS_BUTTON,
                            width: Dimension::Pixels(metrics.cell_size.height as f32 / 2.),
                            height: Dimension::Pixels(metrics.cell_size.height as f32 / 2.),
                        },
                    },
                )
                .vertical_align(VerticalAlign::Middle)
                .item_type(UIItemType::TabBar(item.item.clone()))
                .margin(BoxDimension {
                    left: Dimension::Cells(0.5),
                    right: Dimension::Cells(0.),
                    top: Dimension::Cells(0.2),
                    bottom: Dimension::Cells(0.),
                })
                .padding(BoxDimension {
                    left: Dimension::Cells(0.5),
                    right: Dimension::Cells(0.5),
                    top: Dimension::Cells(0.2),
                    bottom: Dimension::Cells(0.25),
                })
                .border(BoxDimension::new(Dimension::Pixels(1.)))
                .colors(ElementColors {
                    border: BorderColor::default(),
                    bg: new_tab.bg_color.to_linear().into(),
                    text: new_tab.fg_color.to_linear().into(),
                })
                .hover_colors(Some(ElementColors {
                    border: BorderColor::default(),
                    bg: new_tab_hover.bg_color.to_linear().into(),
                    text: new_tab_hover.fg_color.to_linear().into(),
                })),
                TabBarItem::Tab { active: true, .. }
                | TabBarItem::TabGroup { active: true, .. }
                | TabBarItem::CommandOverlay { active: true } => {
                    let bg = bg_color
                        .unwrap_or_else(|| active_tab.bg_color.into())
                        .to_linear();
                    element
                        .vertical_align(look.vertical_align())
                        .item_type(UIItemType::TabBar(item.item.clone()))
                        .margin(look.margin())
                        .padding(look.padding())
                        .border(BoxDimension::new(Dimension::Pixels(TAB_BORDER)))
                        .border_corners(look.corners(true, look.height))
                        .colors(ElementColors {
                            border: BorderColor::new(bg),
                            bg: bg.into(),
                            text: fg_color
                                .unwrap_or_else(|| active_tab.fg_color.into())
                                .to_linear()
                                .into(),
                        })
                }
                TabBarItem::Tab { .. }
                | TabBarItem::TabGroup { .. }
                | TabBarItem::CommandOverlay { .. } => element
                    .vertical_align(look.vertical_align())
                    .item_type(UIItemType::TabBar(item.item.clone()))
                    .margin(look.margin())
                    .padding(look.padding())
                    .border(BoxDimension::new(Dimension::Pixels(TAB_BORDER)))
                    .border_corners(look.corners(false, look.height))
                    .colors({
                        let inactive_tab = colors.inactive_tab();
                        let bg = bg_color
                            .unwrap_or_else(|| inactive_tab.bg_color.into())
                            .to_linear();
                        let edge = colors.inactive_tab_edge().to_linear();
                        let text = match fg_color {
                            Some(fg) => fg.to_linear(),
                            None => {
                                let base_fg = inactive_tab.fg_color.to_linear();
                                if bg_color.is_some() {
                                    tinted_inactive_fg(
                                        bg,
                                        base_fg,
                                        colors.inactive_tab_hover().fg_color.to_linear(),
                                    )
                                } else {
                                    base_fg
                                }
                            }
                        };
                        ElementColors {
                            border: BorderColor {
                                left: bg,
                                right: edge,
                                top: bg,
                                bottom: bg,
                            },
                            bg: bg.into(),
                            text: text.into(),
                        }
                    })
                    .hover_colors({
                        let inactive_tab_hover = colors.inactive_tab_hover();
                        let hbg = bg_color
                            .unwrap_or_else(|| inactive_tab_hover.bg_color.into())
                            .to_linear();
                        let hfg = match fg_color {
                            Some(fg) => fg.to_linear(),
                            None => {
                                let base_hfg = inactive_tab_hover.fg_color.to_linear();
                                if bg_color.is_some() {
                                    lift_contrast(base_hfg, hbg, base_hfg, 7.0)
                                } else {
                                    base_hfg
                                }
                            }
                        };
                        Some(ElementColors {
                            border: BorderColor::new(hbg),
                            bg: hbg.into(),
                            text: hfg.into(),
                        })
                    }),
                TabBarItem::WindowButton(button) => window_button_element(
                    button,
                    self.window_state.contains(window::WindowState::MAXIMIZED),
                    &font,
                    &metrics,
                    &self.config,
                ),
            }
        };

        let num_tabs: f32 = items
            .iter()
            .map(|item| match item.item {
                TabBarItem::NewTabButton
                | TabBarItem::Tab { .. }
                | TabBarItem::TabGroup { .. }
                | TabBarItem::CommandOverlay { .. } => 1.,
                _ => 0.,
            })
            .sum();
        // Each row gets its own share of the window width, so a tab may be
        // that many times wider than it would be on a single row.
        let tabs_per_row = (num_tabs / rows as f32).ceil().max(1.);
        let max_tab_width = ((self.dimensions.pixel_width as f32 / tabs_per_row)
            - (1.5 * metrics.cell_size.width as f32))
            .max(0.);

        // Reserve space for the native titlebar buttons
        if self
            .config
            .window_decorations
            .contains(::window::WindowDecorations::INTEGRATED_BUTTONS)
            && self.config.integrated_title_button_style == IntegratedTitleButtonStyle::MacOsNative
            && !self.window_state.contains(window::WindowState::FULL_SCREEN)
        {
            row_left_status[0].push(
                Element::new(&font, ElementContent::Text("".to_string())).margin(BoxDimension {
                    left: Dimension::Cells(4.0), // FIXME: determine exact width of macos ... buttons
                    right: Dimension::Cells(0.),
                    top: Dimension::Cells(0.),
                    bottom: Dimension::Cells(0.),
                }),
            );
        }

        let stack_layers = stack_layer_colors(&colors, bar_bg);
        let active_tab_idx = self.tab_bar.active_member_index;
        let tab_elem = |item: &TabEntry, tab_idx: usize, active: bool, max_width: f32| {
            let is_group = matches!(item.item, TabBarItem::TabGroup { .. });
            let retitled = match item.item {
                TabBarItem::TabGroup { group_idx, .. } if hinting => hints
                    .get(group_idx)
                    .zip(self.tab_bar.folded().get(group_idx))
                    .map(|(&hint, group)| {
                        hinted_title(
                            &item.title,
                            termwiz::cell::unicode_column_width(&group.text.prefix, None),
                            hint,
                            hint_fg,
                            hint_bg,
                        )
                    }),
                TabBarItem::Tab { .. } if hinting => Some(dimmed_title(&item.title, dim)),
                _ => None,
            };
            let hinted = is_group && retitled.is_some();
            let mut elem = match retitled {
                Some(title) => {
                    let mut shown = item.clone();
                    shown.title = title;
                    item_to_elem(&shown)
                }
                None => item_to_elem(item),
            };
            // The tab bar's font may be proportional, so the hinted item keeps
            // its title's width as it was, cut or not, measured rather than
            // counted in cells: nothing in the bar moves when the hints show.
            if hinted {
                if let Ok(measured) = self.compute_element(
                    &LayoutContext {
                        height: height_context,
                        width: width_context,
                        bounds: euclid::rect(
                            0.,
                            0.,
                            self.dimensions.pixel_width as f32,
                            tab_bar_height,
                        ),
                        metrics: &metrics,
                        gl_state: self.render_state.as_ref().unwrap(),
                        zindex: 10,
                    },
                    &Element::with_line(&font, &item.title, palette),
                ) {
                    elem.min_width = Some(Dimension::Pixels(measured.bounds.width()));
                }
            }
            elem.max_width = Some(Dimension::Pixels(max_width));
            elem.content = match elem.content {
                ElementContent::Text(_) => unreachable!(),
                ElementContent::Poly { .. } => unreachable!(),
                ElementContent::Children(mut kids) => {
                    // Only a tab has a close button: a group's tabs are closed
                    // one by one, and the command overlay's item closes nothing.
                    if self.config.show_close_tab_button_in_tabs
                        && matches!(item.item, TabBarItem::Tab { .. })
                    {
                        kids.push(make_x_button(&font, &metrics, &colors, tab_idx, active));
                    }
                    ElementContent::Children(kids)
                }
            };
            // Mark or outline the front card before adding trailing stack
            // layers so the shell wraps only the front card instead of
            // overwriting the stack's right padding.
            if active {
                elem = look.mark(elem, &font, marker_color);
            } else if is_group {
                let has_painted_bg = style.title_background_paints == TitleBackgroundPaint::Fill
                    && item
                        .title
                        .get_cell(0)
                        .map_or(false, |c| c.attrs().background() != ColorAttribute::Default);
                if let InheritableColor::Color(bg) = elem.colors.bg {
                    if let Some(outline) =
                        inactive_group_outline(has_painted_bg, bg, bar_bg, &colors)
                    {
                        elem = look.outline(elem, &font, outline);
                    }
                }
            }
            if let TabBarItem::TabGroup { group_idx, .. } = item.item {
                let strips = self
                    .tab_bar
                    .folded()
                    .get(group_idx)
                    .map(|g| g.strips.as_slice())
                    .unwrap_or(&[]);
                let has_bg = item
                    .title
                    .get_cell(0)
                    .map_or(false, |c| c.attrs().background() != ColorAttribute::Default);
                let face_shows_primary = has_bg && (!active || style.active_tab_title_background);
                let layers = deck_layer_colors(strips, face_shows_primary, stack_layers);
                elem = look.stack(elem, &font, active, &layers, bar_bg);
            }
            elem
        };

        // Window buttons drawn at the left come before the tabs, and the new
        // tab button after them. The right status of each row is kept as its
        // entries until the layout knows how much room it has.
        let mut lead_eles = vec![];
        let mut tab_items = vec![];
        let mut new_tab_ele = None;
        let mut row_right_entries: Vec<Vec<&TabEntry>> = vec![vec![]; rows];
        for item in items {
            match item.item {
                TabBarItem::LeftStatus(row) => {
                    if let Some(bucket) = row_left_status.get_mut(row) {
                        bucket.push(item_to_elem(item));
                    }
                }
                TabBarItem::RightStatus(row) => {
                    if let Some(bucket) = row_right_entries.get_mut(row) {
                        bucket.push(item);
                    }
                }
                TabBarItem::None => row_right_status[0].push(item_to_elem(item)),
                TabBarItem::WindowButton(_) => {
                    if self.config.integrated_title_button_alignment
                        == IntegratedTitleButtonAlignment::Left
                    {
                        lead_eles.push(item_to_elem(item))
                    } else {
                        row_right_status[0].push(item_to_elem(item))
                    }
                }
                TabBarItem::Tab { tab_idx, active } => tab_items.push((item, tab_idx, active)),
                // A group's tab index would only number a close button, which
                // a group does not have.
                TabBarItem::TabGroup { active, .. } => tab_items.push((item, 0, active)),
                TabBarItem::CommandOverlay { active } => tab_items.push((item, 0, active)),
                TabBarItem::NewTabButton => new_tab_ele = Some(item_to_elem(item)),
                TabBarItem::TabGroupStub { .. } => {}
            }
        }
        let window_buttons_at_left = self
            .config
            .window_decorations
            .contains(window::WindowDecorations::INTEGRATED_BUTTONS)
            && (self.config.integrated_title_button_alignment
                == IntegratedTitleButtonAlignment::Left
                || self.config.integrated_title_button_style
                    == IntegratedTitleButtonStyle::MacOsNative);

        let left_padding = if window_buttons_at_left {
            if self.config.integrated_title_button_style == IntegratedTitleButtonStyle::MacOsNative
            {
                if !self.window_state.contains(window::WindowState::FULL_SCREEN) {
                    Dimension::Pixels(70.0)
                } else {
                    Dimension::Cells(0.5)
                }
            } else {
                Dimension::Pixels(0.0)
            }
        } else {
            Dimension::Cells(0.5)
        };

        let tab_run = |eles: Vec<Element>, padding_left: Dimension| {
            Element::new(&font, ElementContent::Children(eles))
                .vertical_align(look.vertical_align())
                .colors(bar_colors.clone())
                .padding(BoxDimension {
                    left: padding_left,
                    right: Dimension::Cells(0.),
                    top: Dimension::Cells(0.),
                    bottom: Dimension::Cells(0.),
                })
                .zindex(1)
        };

        let border = self.get_os_border();
        let layout_context = LayoutContext {
            height: height_context,
            width: width_context,
            bounds: euclid::rect(
                border.left.get() as f32,
                0.,
                self.dimensions.pixel_width as f32 - (border.left + border.right).get() as f32,
                tab_bar_height,
            ),
            metrics: &metrics,
            gl_state: self.render_state.as_ref().unwrap(),
            zindex: 10,
        };

        let measure = |ele: Element| -> anyhow::Result<f32> {
            Ok(self.compute_element(&layout_context, &ele)?.bounds.width())
        };

        // Active folded tab group eligible for inline local expansion. Disabled
        // while group jump hints are active so every group stays folded with
        // its hint badge in place.
        let active_expand: Option<(usize, usize)> =
            if self.config.tab_group_expand_active && !hinting {
                tab_items
                    .iter()
                    .enumerate()
                    .find_map(|(i, (item, _, active))| {
                        if *active {
                            if let TabBarItem::TabGroup { group_idx, .. } = item.item {
                                return Some((i, group_idx));
                            }
                        }
                        None
                    })
            } else {
                None
            };

        // The active group's capsule, opened at the widest choice whose
        // worst-case width across every offset passes `fits`, paired with its
        // actual laid-out width for row packing. None, which leaves the group
        // folded, when no choice passes or the capsule as built comes out wider
        // than `fits` allows. `fits` sees every choice's worst-case width
        // before anything is built, so a `fits` that passes none only measures
        // them.
        let stub_width_cache: std::cell::RefCell<HashMap<String, f32>> =
            std::cell::RefCell::new(HashMap::new());
        let build_expanded_capsule = |group_idx: usize,
                                      member_title_cells: Option<usize>,
                                      member_max_px: f32,
                                      fits: &dyn Fn(f32) -> bool|
         -> anyhow::Result<Option<(Element, f32)>> {
            let Some(group) = self.tab_bar.folded().get(group_idx) else {
                return Ok(None);
            };
            let (popup_bg, popup_border, popup_cell_bg) = popup_chrome_colors(bar_bg, &colors);
            let hover_fg = colors.inactive_tab_hover().fg_color.to_linear();
            let cell_width = metrics.cell_size.width as f32;
            let (outer_pad_x, inner_pad_x, capsule_height) = look.local_expand_capsule_geometry();
            let capsule_chrome_w = 2. * (outer_pad_x + inner_pad_x);
            let stub_gap = look.stub_gap(cell_width);
            let show_index = self.config.show_tab_index_in_tab_bar;
            let zero_based = self.config.tab_and_split_indices_are_zero_based;
            let group_margin_right = look.group_margin().right.evaluate_as_pixels(width_context);

            let group_entries = group.entries(active_tab_idx);
            let make_member_elem =
                |tab_idx: usize, active: bool, entry: &TabEntry, right_gap: f32| -> Element {
                    let fitted = match member_title_cells {
                        Some(cells) => cut_title(entry, cells, self.tab_bar.folded()),
                        None => entry.clone(),
                    };
                    let mut elem = item_to_elem(&fitted);
                    elem.max_width = Some(Dimension::Pixels(member_max_px));
                    elem.content = match elem.content {
                        ElementContent::Children(mut kids) => {
                            if self.config.show_close_tab_button_in_tabs {
                                kids.push(make_x_button(&font, &metrics, &colors, tab_idx, active));
                            }
                            ElementContent::Children(kids)
                        }
                        other => other,
                    };
                    if !active {
                        if let InheritableColor::Color(bg) = elem.colors.bg {
                            let bg = if bg == bar_bg || bg == popup_bg {
                                elem.colors.bg = popup_cell_bg.into();
                                elem.colors.border = BorderColor::new(popup_cell_bg);
                                popup_cell_bg
                            } else {
                                bg
                            };
                            elem.colors.text = popup_sibling_fg(bg, hover_fg).into();
                            let hbg = lift_contrast(bg, bg, hover_fg, 1.15);
                            let hfg = lift_contrast(hover_fg, hbg, hover_fg, 9.0);
                            elem.hover_colors = Some(ElementColors {
                                border: BorderColor::new(hbg),
                                bg: hbg.into(),
                                text: hfg.into(),
                            });
                        }
                    } else {
                        elem = look.mark(elem, &font, marker_color);
                    }
                    elem.vertical_align = VerticalAlign::Middle;
                    elem.margin = BoxDimension {
                        left: Dimension::Pixels(0.),
                        right: Dimension::Pixels(right_gap),
                        top: Dimension::Pixels(0.),
                        bottom: Dimension::Pixels(0.),
                    };
                    elem
                };

            let mut member_widths = Vec::with_capacity(group_entries.len());
            for (tab_idx, active, entry) in &group_entries {
                let probe = make_member_elem(*tab_idx, *active, entry, 0.);
                member_widths.push(measure(probe)?);
            }

            let measure_stub =
                |label: String, scroll_to_end: Option<bool>| -> anyhow::Result<f32> {
                    if let Some(&w) = stub_width_cache.borrow().get(&label) {
                        return Ok(w);
                    }
                    let w = measure(make_local_expand_stub(
                        &font,
                        &look,
                        label.clone(),
                        group_idx,
                        scroll_to_end,
                        0.,
                        None,
                        style.title_background_paints,
                        bar_bg,
                        popup_bg,
                        popup_cell_bg,
                        &colors,
                    ))?;
                    stub_width_cache.borrow_mut().insert(label, w);
                    Ok(w)
                };
            let cap_label = format_stub_label(
                Some(&group.label),
                &(0..0),
                &[],
                0,
                StubDirection::Header,
                show_index,
                zero_based,
            );
            let cap_w = measure_stub(cap_label.clone(), None)?;
            let left_stub_w = |rel: Range<usize>| -> anyhow::Result<f32> {
                let left_range = (group.tabs.start + rel.start)..(group.tabs.start + rel.end);
                let left_marks: Vec<(usize, &str)> = group
                    .marks
                    .iter()
                    .filter(|(idx, _)| left_range.contains(idx))
                    .map(|(idx, g)| (*idx, g.as_str()))
                    .collect();
                let label = format_stub_label(
                    Some(&group.label),
                    &left_range,
                    &left_marks,
                    2,
                    StubDirection::Left,
                    show_index,
                    zero_based,
                );
                measure_stub(label, Some(false))
            };
            let right_stub_w = |rel: Range<usize>| -> anyhow::Result<f32> {
                let right_range = (group.tabs.start + rel.start)..(group.tabs.start + rel.end);
                let right_marks: Vec<(usize, &str)> = group
                    .marks
                    .iter()
                    .filter(|(idx, _)| right_range.contains(idx))
                    .map(|(idx, g)| (*idx, g.as_str()))
                    .collect();
                let label = format_stub_label(
                    None,
                    &right_range,
                    &right_marks,
                    2,
                    StubDirection::Right,
                    show_index,
                    zero_based,
                );
                measure_stub(label, Some(true))
            };

            let mut candidates: Vec<(LocalExpandChoice, f32)> = Vec::with_capacity(4);
            let mut push_cand = |choice: LocalExpandChoice| -> anyhow::Result<()> {
                let w = local_expand_worst_width_with_stubs(
                    &member_widths,
                    choice,
                    cap_w,
                    capsule_chrome_w,
                    look.tab_gap_px,
                    stub_gap,
                    &left_stub_w,
                    &right_stub_w,
                )? + group_margin_right;
                candidates.push((choice, w));
                Ok(())
            };
            if group_entries.len() <= LOCAL_EXPAND_ALL_MAX_TABS {
                push_cand(LocalExpandChoice::All)?;
            }
            for radius in [2usize, 1] {
                if radius * 2 + 1 < group_entries.len() {
                    push_cand(LocalExpandChoice::Radius(radius))?;
                }
            }
            push_cand(LocalExpandChoice::Radius(0))?;

            let Some(&(choice, _)) = candidates.iter().find(|(_, w)| fits(*w)) else {
                return Ok(None);
            };

            let active_offset = active_tab_idx
                .and_then(|idx| idx.checked_sub(group.tabs.start))
                .filter(|&off| off < group_entries.len())
                .unwrap_or(0);
            let window = local_expand_window(group_entries.len(), active_offset, choice.radius());

            let inactive_bg = colors.inactive_tab().bg_color.to_linear();
            let has_right_stub = window.end < group_entries.len();
            let mut capsule_children = Vec::with_capacity(window.len() + 2);
            if window.start == 0 {
                if has_right_stub {
                    capsule_children.push(make_local_expand_stub(
                        &font,
                        &look,
                        cap_label,
                        group_idx,
                        None,
                        stub_gap,
                        None,
                        style.title_background_paints,
                        bar_bg,
                        popup_bg,
                        popup_cell_bg,
                        &colors,
                    ));
                }
            } else {
                let left_range = group.tabs.start..(group.tabs.start + window.start);
                let left_marks: Vec<(usize, &str)> = group
                    .marks
                    .iter()
                    .filter(|(idx, _)| left_range.contains(idx))
                    .map(|(idx, g)| (*idx, g.as_str()))
                    .collect();
                let left_label = format_stub_label(
                    Some(&group.label),
                    &left_range,
                    &left_marks,
                    2,
                    StubDirection::Left,
                    show_index,
                    zero_based,
                );
                let left_tint = pick_stub_tint_color(
                    &group.titles,
                    group.tabs.start,
                    &left_range,
                    &left_marks,
                    palette,
                    bar_bg,
                    inactive_bg,
                );
                capsule_children.push(make_local_expand_stub(
                    &font,
                    &look,
                    left_label,
                    group_idx,
                    Some(false),
                    stub_gap,
                    left_tint,
                    style.title_background_paints,
                    bar_bg,
                    popup_bg,
                    popup_cell_bg,
                    &colors,
                ));
            }

            for offset in window.clone() {
                let (tab_idx, active, entry) = &group_entries[offset];
                let is_last_visible = offset + 1 == window.end;
                let right_gap = if !is_last_visible {
                    look.tab_gap_px
                } else if has_right_stub {
                    stub_gap
                } else {
                    0.
                };
                capsule_children.push(make_member_elem(*tab_idx, *active, entry, right_gap));
            }

            if has_right_stub {
                let right_range = (group.tabs.start + window.end)..group.tabs.end;
                let right_marks: Vec<(usize, &str)> = group
                    .marks
                    .iter()
                    .filter(|(idx, _)| right_range.contains(idx))
                    .map(|(idx, g)| (*idx, g.as_str()))
                    .collect();
                let right_label = format_stub_label(
                    None,
                    &right_range,
                    &right_marks,
                    2,
                    StubDirection::Right,
                    show_index,
                    zero_based,
                );
                let right_tint = pick_stub_tint_color(
                    &group.titles,
                    group.tabs.start,
                    &right_range,
                    &right_marks,
                    palette,
                    bar_bg,
                    inactive_bg,
                );
                capsule_children.push(make_local_expand_stub(
                    &font,
                    &look,
                    right_label,
                    group_idx,
                    Some(true),
                    0.,
                    right_tint,
                    style.title_background_paints,
                    bar_bg,
                    popup_bg,
                    popup_cell_bg,
                    &colors,
                ));
            }

            let inner_capsule = Element::new(&font, ElementContent::Children(capsule_children))
                .vertical_align(VerticalAlign::Top)
                .margin(BoxDimension::new(Dimension::Pixels(0.)))
                .padding(pixel_box(PixelDimension {
                    left: inner_pad_x,
                    right: inner_pad_x,
                    top: 0.,
                    bottom: 0.,
                }))
                .border(BoxDimension::new(Dimension::Pixels(0.)))
                .border_corners(look.popup_corners_inset(capsule_height, TAB_BORDER))
                .colors(ElementColors {
                    border: BorderColor::new(popup_bg),
                    bg: popup_bg.into(),
                    text: bar_colors.text.clone(),
                });
            let outer_capsule = Element::new(&font, ElementContent::Children(vec![inner_capsule]))
                .item_type(UIItemType::TabBar(TabBarItem::TabGroupStub {
                    group_idx,
                    scroll_to_end: None,
                }))
                .vertical_align(look.vertical_align())
                .margin(look.group_margin())
                .padding(pixel_box(PixelDimension {
                    left: outer_pad_x,
                    right: outer_pad_x,
                    top: TAB_BORDER,
                    bottom: TAB_BORDER,
                }))
                .border(BoxDimension::new(Dimension::Pixels(0.)))
                .border_corners(look.popup_corners(capsule_height))
                .colors(ElementColors {
                    border: BorderColor::new(popup_border),
                    bg: popup_border.into(),
                    text: bar_colors.text.clone(),
                });
            let actual_w = measure(outer_capsule.clone())?;
            if !fits(actual_w) {
                return Ok(None);
            }
            Ok(Some((outer_capsule, actual_w)))
        };
        let status_width = |status: &Vec<Element>| -> anyhow::Result<f32> {
            if status.is_empty() {
                Ok(0.)
            } else {
                measure(Element::new(
                    &font,
                    ElementContent::Children(status.clone()),
                ))
            }
        };
        // The status of one row as elements: its entries, then any window
        // buttons drawn at the right. With a status box, a run too wide for
        // the box loses cells from its start, so its end stays visible.
        // The box is tab_bar_status_width characters wide, a character being
        // the average width of the lowercase letters and digits in the tab bar
        // font, which is what a branch name or a count is spelled in. The
        // font's cell is no guide: for a proportional font it is wider than
        // most letters, so a box sized in cells comes out much wider than the
        // text it holds.
        let status_box = if self.config.tab_bar_status_width > 0. {
            const SAMPLE: &str = "abcdefghijklmnopqrstuvwxyz0123456789";
            let sample = measure(Element::new(
                &font,
                ElementContent::Text(SAMPLE.to_string()),
            ))?;
            self.config.tab_bar_status_width * sample / SAMPLE.len() as f32
        } else {
            0.
        };
        let right_status_eles =
            |entries: &[&TabEntry], others: Vec<Element>| -> anyhow::Result<Vec<Element>> {
                let mut eles = vec![];
                if let Some((first, rest)) = entries.split_first() {
                    let mut run = (*first).clone();
                    for entry in rest {
                        run.title.append_line(entry.title.clone(), SEQ_ZERO);
                    }
                    if status_box > 0. {
                        let width_without = |drop: usize| -> anyhow::Result<f32> {
                            let mut trimmed = run.clone();
                            for _ in 0..drop {
                                trimmed.title.remove_cell(0, SEQ_ZERO);
                            }
                            measure(item_to_elem(&trimmed))
                        };
                        if width_without(0)? > status_box {
                            // The fewest leading cells whose removal lets the run fit.
                            let (mut fits, mut too_wide) = (run.title.len(), 0);
                            while fits - too_wide > 1 {
                                let mid = (fits + too_wide) / 2;
                                if width_without(mid)? <= status_box {
                                    fits = mid;
                                } else {
                                    too_wide = mid;
                                }
                            }
                            for _ in 0..fits {
                                run.title.remove_cell(0, SEQ_ZERO);
                            }
                        }
                    }
                    eles.push(item_to_elem(&run));
                }
                eles.extend(others);
                Ok(eles)
            };

        let fit_titles_enabled = self.config.tab_min_width > 0;
        let mut fit_report = None;

        let content = if rows > 1 || fit_titles_enabled || status_box > 0. {
            // Fill the rows in order: each row takes tabs while their laid-out
            // widths fit beside that row's status areas, and the last row takes
            // whatever is left. A Block child starts a new line in the box
            // model, so one Block per row is what stacks them. Each row carries
            // its own status areas, so a second row can show status of its own
            // beside its tabs. max_tab_width is sized so that `rows` rows hold
            // every tab, so filling never needs more rows than an even split.
            //
            // With tab_bar_status_width set, the right status of every row is
            // given that fixed width instead of the width of its current text,
            // so what the status says never moves a tab to another row.
            let row_padding = |row: usize| {
                if row == 0 {
                    left_padding
                } else {
                    Dimension::Cells(0.5)
                }
            };
            // The room for tabs on each row, for as many rows as a fit report
            // may ask about; rows past the configured count have no status of
            // their own beyond the status box.
            let mut caps = vec![];
            for row in 0..rows.max(FIT_ROWS_LIMIT) {
                let left = match row_left_status.get(row) {
                    Some(status) => status_width(status)?,
                    None => 0.,
                };
                let right = if status_box > 0. {
                    status_box
                } else if row < rows {
                    status_width(&right_status_eles(
                        &row_right_entries[row],
                        row_right_status[row].clone(),
                    )?)?
                } else {
                    0.
                };
                caps.push(
                    layout_context.bounds.width()
                        - row_padding(row).evaluate_as_pixels(layout_context.width)
                        - left
                        - right,
                );
            }

            // Each row's elements, top row first.
            let mut row_tabs: Vec<Vec<Element>> = vec![];
            if fit_titles_enabled {
                // Titles are cut, never below tab_min_width, only as far as
                // the rows need; the new tab button never takes a row of its
                // own and is left out when the last row has no room for it.
                let lead_width: f32 = lead_eles
                    .iter()
                    .map(|ele| measure(ele.clone()))
                    .sum::<anyhow::Result<f32>>()?;
                caps[0] -= lead_width;
                let title_len: Vec<usize> = tab_items
                    .iter()
                    .map(|(item, _, _)| item.title.len())
                    .collect();
                // An open group shows its own tabs' titles, which can be
                // longer than any title the folded bar shows.
                let open_len = active_expand
                    .and_then(|(_, group_idx)| self.tab_bar.folded().get(group_idx))
                    .and_then(|group| group.titles.iter().map(|title| title.len()).max())
                    .unwrap_or(0);
                let max_len = title_len.iter().copied().max().unwrap_or(0).max(open_len);
                let floor = self.config.tab_min_width.min(max_len);
                let mut measured: HashMap<(usize, usize), f32> = HashMap::new();
                let mut widths_at = |cells: usize| -> anyhow::Result<Vec<f32>> {
                    let mut widths = Vec::with_capacity(tab_items.len());
                    for (i, (item, tab_idx, active)) in tab_items.iter().enumerate() {
                        let cells = cells.min(title_len[i]);
                        let width = match measured.get(&(i, cells)) {
                            Some(width) => *width,
                            None => {
                                let ele = tab_elem(
                                    &cut_title(item, cells, self.tab_bar.folded()),
                                    *tab_idx,
                                    *active,
                                    f32::MAX,
                                );
                                let width = measure(ele)?;
                                measured.insert((i, cells), width);
                                width
                            }
                        };
                        widths.push(width);
                    }
                    Ok(widths)
                };
                // An active group that opens in place is fitted at its
                // narrowest capsule, so titles are cut, and rows counted, for
                // the bar that is drawn rather than the folded one. When it
                // opens, it opens as wide as the room left at that cut.
                let narrowest_capsule = |cells: usize| -> anyhow::Result<Option<f32>> {
                    let Some((_, group_idx)) = active_expand else {
                        return Ok(None);
                    };
                    let least = std::cell::Cell::new(None::<f32>);
                    build_expanded_capsule(group_idx, Some(cells), f32::MAX, &|width| {
                        least.set(Some(least.get().map_or(width, |l| l.min(width))));
                        false
                    })?;
                    Ok(least.get())
                };
                let (title_width, rows_min, rows_full, opens) = fit_titles_open(
                    &mut widths_at,
                    narrowest_capsule,
                    active_expand.map(|(expand_idx, _)| expand_idx),
                    &caps,
                    rows,
                    floor,
                    max_len,
                )?;
                let mut widths = widths_at(title_width)?;
                let mut expanded_slot: Option<(usize, Element)> = None;
                if let Some((expand_idx, group_idx)) = active_expand.filter(|_| opens) {
                    let folded_widths = widths.clone();
                    let fits = |width: f32| {
                        expanded_capsule_fits(&folded_widths, expand_idx, width, &caps, rows)
                    };
                    let member_title_cells = if title_width < max_len {
                        Some(title_width)
                    } else {
                        None
                    };
                    if let Some((capsule, actual_w)) =
                        build_expanded_capsule(group_idx, member_title_cells, f32::MAX, &fits)?
                    {
                        widths[expand_idx] = actual_w;
                        expanded_slot = Some((expand_idx, capsule));
                    }
                }
                let ranges = (self.place_tabs)(&widths, &caps, rows);

                let new_tab_row = match &new_tab_ele {
                    Some(ele) => {
                        let row = ranges.iter().rposition(|r| !r.is_empty()).unwrap_or(0);
                        let used: f32 = widths[ranges[row].clone()].iter().sum();
                        if used + measure(ele.clone())? <= caps[row] {
                            Some(row)
                        } else {
                            None
                        }
                    }
                    None => None,
                };
                for (row, range) in ranges.iter().enumerate() {
                    let mut mine = vec![];
                    if row == 0 {
                        mine.append(&mut lead_eles);
                    }
                    for i in range.clone() {
                        if expanded_slot.as_ref().map_or(false, |(idx, _)| *idx == i) {
                            mine.push(expanded_slot.take().unwrap().1);
                        } else {
                            let (item, tab_idx, active) = tab_items[i];
                            let item = cut_title(item, title_width, self.tab_bar.folded());
                            mine.push(tab_elem(&item, tab_idx, active, caps[row].max(0.)));
                        }
                    }
                    if new_tab_row == Some(row) {
                        if let Some(ele) = new_tab_ele.take() {
                            mine.push(ele);
                        }
                    }
                    row_tabs.push(mine);
                }
                fit_report = Some(TabBarFit {
                    rows,
                    rows_min,
                    rows_full,
                    title_width,
                    tabs_per_row: ranges.iter().map(|r| r.len()).collect(),
                });
            } else {
                // Each tab is capped at max_tab_width, which is sized so that
                // `rows` rows hold every tab; the last row takes whatever is left.
                let lead_len = lead_eles.len();
                let mut eles = lead_eles;
                for (item, tab_idx, active) in &tab_items {
                    eles.push(tab_elem(item, *tab_idx, *active, max_tab_width));
                }
                eles.extend(new_tab_ele.take());
                let mut widths = eles
                    .iter()
                    .map(|ele| measure(ele.clone()))
                    .collect::<anyhow::Result<Vec<f32>>>()?;
                if let Some((expand_idx, group_idx)) = active_expand {
                    let slot = lead_len + expand_idx;
                    let folded_widths = widths.clone();
                    let fits = |width: f32| {
                        expanded_capsule_fits(&folded_widths, slot, width, &caps, rows)
                    };
                    if let Some((capsule, actual_w)) =
                        build_expanded_capsule(group_idx, None, max_tab_width, &fits)?
                    {
                        eles[slot] = capsule;
                        widths[slot] = actual_w;
                    }
                }
                let ranges = (self.place_tabs)(&widths, &caps, rows);
                let mut eles = eles.into_iter();
                for range in ranges {
                    row_tabs.push(eles.by_ref().take(range.len()).collect());
                }
            }

            let row_height = tab_bar_height / rows as f32;
            let mut row_eles = vec![];

            for (row, mine) in row_tabs.into_iter().enumerate() {
                let mut row_children = vec![];
                let left = std::mem::take(&mut row_left_status[row]);
                if !left.is_empty() {
                    row_children.push(
                        Element::new(&font, ElementContent::Children(left))
                            .colors(bar_colors.clone()),
                    );
                }
                row_children.push(tab_run(mine, row_padding(row)));
                let right = right_status_eles(
                    &row_right_entries[row],
                    std::mem::take(&mut row_right_status[row]),
                )?;
                if !right.is_empty() {
                    let mut status = Element::new(&font, ElementContent::Children(right))
                        .colors(bar_colors.clone())
                        .float(Float::Right);
                    if status_box > 0. {
                        // The box keeps its width whatever it holds, and its
                        // text sits against its right edge.
                        status = Element::new(&font, ElementContent::Children(vec![status]))
                            .colors(bar_colors.clone())
                            .min_width(Some(Dimension::Pixels(status_box)))
                            .max_width(Some(Dimension::Pixels(status_box)))
                            .float(Float::Right);
                    }
                    row_children.push(status);
                }

                // No vertical_align here: aligning a row to the bottom of the
                // whole bar makes it claim the bar's full height, which pushes
                // the next row past the bottom edge where it is clipped. The
                // tabs inside each row are aligned by tab_run instead.
                row_eles.push(
                    Element::new(&font, ElementContent::Children(row_children))
                        .display(DisplayType::Block)
                        .min_width(Some(Dimension::Pixels(self.dimensions.pixel_width as f32)))
                        .min_height(Some(Dimension::Pixels(row_height)))
                        .colors(bar_colors.clone()),
                );
            }

            ElementContent::Children(row_eles)
        } else {
            let mut children = vec![];

            let left = std::mem::take(&mut row_left_status[0]);
            let right_eles = right_status_eles(
                &row_right_entries[0],
                std::mem::take(&mut row_right_status[0]),
            )?;
            let left_w = status_width(&left)?;
            let right_w = status_width(&right_eles)?;
            if !left.is_empty() {
                children.push(
                    Element::new(&font, ElementContent::Children(left)).colors(bar_colors.clone()),
                );
            }

            let lead_len = lead_eles.len();
            let mut left_eles = lead_eles;
            for (item, tab_idx, active) in &tab_items {
                left_eles.push(tab_elem(item, *tab_idx, *active, max_tab_width));
            }
            left_eles.extend(new_tab_ele.take());
            if let Some((expand_idx, group_idx)) = active_expand {
                let slot = lead_len + expand_idx;
                let mut other_w = left_padding.evaluate_as_pixels(width_context) + left_w + right_w;
                for (idx, el) in left_eles.iter().enumerate() {
                    if idx != slot {
                        other_w += measure(el.clone())?;
                    }
                }
                let available_budget = (layout_context.bounds.width() - other_w).max(0.);
                let fits = |width: f32| width <= available_budget;
                if let Some((capsule, _)) =
                    build_expanded_capsule(group_idx, None, max_tab_width, &fits)?
                {
                    left_eles[slot] = capsule;
                }
            }
            children.push(tab_run(left_eles, left_padding));
            children.push(
                Element::new(&font, ElementContent::Children(right_eles))
                    .colors(bar_colors.clone())
                    .float(Float::Right),
            );

            ElementContent::Children(children)
        };

        let tabs = Element::new(&font, content)
            .display(DisplayType::Block)
            .item_type(UIItemType::TabBar(TabBarItem::None))
            .min_width(Some(Dimension::Pixels(self.dimensions.pixel_width as f32)))
            .min_height(Some(Dimension::Pixels(tab_bar_height)))
            .vertical_align(look.vertical_align())
            .colors(bar_colors.clone());

        let mut computed = self.compute_element(&layout_context, &tabs)?;

        computed.translate(euclid::vec2(
            0.,
            if self.config.tab_bar_at_bottom {
                self.dimensions.pixel_height as f32
                    - (computed.bounds.height() + border.bottom.get() as f32)
            } else {
                border.top.get() as f32
            },
        ));

        // The open popup: the group's tabs, drawn by the same element code as
        // the bar's tabs, in a box of the bar's color with the style's
        // corners, next to the group's item, with a point aimed at it.
        let open_group = self.open_popup_tab().and_then(|open| {
            let group_idx = self.tab_bar.folded_group_of(open)?;
            let ui_items = computed.ui_items();
            let anchor = find_group_popup_anchor(
                &ui_items,
                group_idx,
                &self.tab_bar.folded()[group_idx].tabs,
            )?;
            Some((group_idx, anchor))
        });
        let popup = match open_group {
            Some((group_idx, anchor)) => {
                let group = &self.tab_bar.folded()[group_idx];
                let active_tab = active_tab_idx;
                // Each tab is led by its hint, a key that activates it, in
                // quick select's label colors; the tab it was opened for is
                // marked in those colors too.
                let hints =
                    tabgrouppopup::hints(&self.config.quick_select_alphabet, group.tabs.len());
                let (hint_fg, hint_bg) = tabgrouppopup::hint_colors(&self.config, palette);
                let marked = self.get_modal().and_then(|modal| {
                    modal
                        .downcast_ref::<tabgrouppopup::TabGroupPopup>()
                        .and_then(|popup| popup.marked)
                });
                let (popup_bg, popup_border, popup_cell_bg) = popup_chrome_colors(bar_bg, &colors);
                let hover_fg = colors.inactive_tab_hover().fg_color.to_linear();
                let cell_width = metrics.cell_size.width as f32;
                let cell_height = metrics.cell_size.height as f32;
                let window_width = self.dimensions.pixel_width as f32;
                let window_height = self.dimensions.pixel_height as f32;
                let popup_margin = (4. * width_context.dpi / 72.).round().max(4.);
                let point_height = (cell_height * 0.5).round().max(4.);
                let point_width = (point_height * 1.6).round();
                let at_bottom = self.config.tab_bar_at_bottom;

                let popup_context = LayoutContext {
                    height: height_context,
                    width: width_context,
                    bounds: euclid::rect(
                        0.,
                        0.,
                        (window_width - 2. * popup_margin).max(1.),
                        window_height,
                    ),
                    metrics: &metrics,
                    gl_state: self.render_state.as_ref().unwrap(),
                    zindex: 100,
                };

                let make_hint_elem =
                    |hint: char, tab_idx: usize, surface_bg: LinearRgba, right_gap: Dimension| {
                        let badge_border = if contrast_ratio(hint_bg, surface_bg) < 2.2 {
                            hint_fg
                        } else {
                            hint_bg
                        };
                        Element::new(&font, ElementContent::Text(hint.to_string()))
                            .vertical_align(VerticalAlign::Middle)
                            .margin(BoxDimension {
                                left: Dimension::Pixels(0.),
                                right: right_gap,
                                top: Dimension::Pixels(0.),
                                bottom: Dimension::Pixels(0.),
                            })
                            .padding(BoxDimension {
                                left: Dimension::Cells(0.25),
                                right: Dimension::Cells(0.25),
                                top: Dimension::Pixels(0.),
                                bottom: Dimension::Pixels(0.),
                            })
                            .border(BoxDimension::new(Dimension::Pixels(TAB_BORDER)))
                            .colors(ElementColors {
                                border: BorderColor::new(badge_border),
                                bg: hint_bg.into(),
                                text: hint_fg.into(),
                            })
                            .item_type(UIItemType::TabGroupPopup(Some(tab_idx)))
                    };
                let marked_ring_color = lift_contrast(hint_bg, popup_bg, hint_fg, 3.0);

                let group_entries = group.entries(active_tab);
                let safe_inline_gap = if look.tab_gap_px < 0. {
                    Dimension::Pixels((cell_width * 0.45).round().max(6.))
                } else {
                    look.style.tab_gap
                };
                let mut inline_entries = Vec::with_capacity(group_entries.len() * 2);
                let mut total_inline_width = 0.0f32;
                let mut max_inline_item_width = 0.0f32;
                let entry_count = group_entries.len();
                for (k, (tab_idx, active, entry)) in group_entries.iter().enumerate() {
                    let mut pair_width = 0.0f32;
                    if let Some(&hint) = hints.get(k) {
                        let hint_el =
                            make_hint_elem(hint, *tab_idx, popup_bg, Dimension::Cells(0.2));
                        let hint_w = self
                            .compute_element(&popup_context, &hint_el)?
                            .bounds
                            .width();
                        total_inline_width += hint_w;
                        pair_width += hint_w;
                        inline_entries.push(hint_el);
                    }
                    let mut elem = item_to_elem(entry);
                    if !*active {
                        if let InheritableColor::Color(bg) = elem.colors.bg {
                            let bg = if bg == bar_bg || bg == popup_bg {
                                elem.colors.bg = popup_cell_bg.into();
                                elem.colors.border = BorderColor::new(popup_cell_bg);
                                popup_cell_bg
                            } else {
                                bg
                            };
                            elem.colors.text = popup_sibling_fg(bg, hover_fg).into();
                            let hbg = lift_contrast(bg, bg, hover_fg, 1.15);
                            let hfg = lift_contrast(hover_fg, hbg, hover_fg, 9.0);
                            elem.hover_colors = Some(ElementColors {
                                border: BorderColor::new(hbg),
                                bg: hbg.into(),
                                text: hfg.into(),
                            });
                        }
                    }
                    if *active {
                        elem = look.mark(elem, &font, marker_color);
                    } else if marked == group.ids.get(k).copied() {
                        elem = look.ring(elem, &font, marked_ring_color);
                    }
                    elem.margin.right = if k + 1 < entry_count {
                        safe_inline_gap
                    } else {
                        Dimension::Pixels(0.)
                    };
                    elem.item_type = Some(UIItemType::TabGroupPopup(Some(*tab_idx)));
                    let measured_w = self.compute_element(&popup_context, &elem)?.bounds.width();
                    total_inline_width += measured_w;
                    pair_width += measured_w;
                    max_inline_item_width = max_inline_item_width.max(pair_width);
                    inline_entries.push(elem);
                }

                let popup_pad_x = Dimension::Cells(0.4).evaluate_as_pixels(width_context);
                let popup_pad_y = Dimension::Cells(0.2).evaluate_as_pixels(height_context);
                let entry_margin_y = match look.style.tab_vertical_align {
                    TabVerticalAlign::TerminalEdge => {
                        Dimension::Cells(0.2).evaluate_as_pixels(height_context)
                    }
                    TabVerticalAlign::Middle => 0.,
                };
                let single_popup_height =
                    look.height + entry_margin_y + 2. * popup_pad_y + 2. * TAB_BORDER;
                let (single_outer_pad, single_inner_pad) =
                    look.outline_split(single_popup_height, popup_pad_x, popup_pad_y);
                let max_inline_content_w = (window_width
                    - 2. * popup_margin
                    - single_outer_pad.left
                    - single_outer_pad.right
                    - single_inner_pad.left
                    - single_inner_pad.right)
                    .max(1.);

                let (popup_box, pointer_inset) = if total_inline_width <= max_inline_content_w {
                    if let Some(modal) = self.get_modal() {
                        if let Some(popup) = modal.downcast_ref::<tabgrouppopup::TabGroupPopup>() {
                            popup.resolve_scroll_row(0, None, 1);
                        }
                    }
                    let inner_popup = Element::new(&font, ElementContent::Children(inline_entries))
                        .vertical_align(VerticalAlign::Top)
                        .padding(pixel_box(single_inner_pad))
                        .border(BoxDimension::new(Dimension::Pixels(0.)))
                        .border_corners(look.popup_corners_inset(single_popup_height, TAB_BORDER))
                        .colors(ElementColors {
                            border: BorderColor::new(popup_bg),
                            bg: popup_bg.into(),
                            text: bar_colors.text.clone(),
                        });
                    let popup_box =
                        Element::new(&font, ElementContent::Children(vec![inner_popup]))
                            .item_type(UIItemType::TabGroupPopup(None))
                            .vertical_align(VerticalAlign::Middle)
                            .padding(pixel_box(single_outer_pad))
                            .border(BoxDimension::new(Dimension::Pixels(0.)))
                            .border_corners(look.popup_corners(single_popup_height))
                            .colors(ElementColors {
                                border: BorderColor::new(popup_border),
                                bg: popup_border.into(),
                                text: bar_colors.text.clone(),
                            });
                    (popup_box, look.corner_x.max(cell_height / 2.))
                } else {
                    // Too many tabs for one horizontal row: lay out an aligned
                    // multi-column grid anchored to the folder, scrolling cleanly
                    // if the rows exceed available vertical room.
                    let ring_w = look.marker_width.max(2.);
                    let corner_run = look.grid_corner_run(cell_height);
                    let grid_pad_x = (cell_width * 0.5).round().max(corner_run * 0.85).max(8.);
                    let grid_pad_y = (cell_height * 0.35).round().max(6.);
                    let col_gap = (cell_width * 0.5).round().max(6.);
                    let row_gap = (cell_height * 0.18).round().max(4.);
                    let cell_pad_x = (cell_width * 0.45).round().max(ring_w + 3.).max(6.);
                    let cell_pad_y = (cell_height * 0.18).round().max(ring_w + 1.).max(3.);
                    let cell_content_h = cell_height
                        + if hints.is_empty() {
                            0.
                        } else {
                            2. * TAB_BORDER
                        };
                    let grid_row_h = cell_content_h + 2. * cell_pad_y;
                    let footer_h = cell_height + 2. * cell_pad_y;

                    let chrome_x = 2. * (TAB_BORDER + grid_pad_x);
                    let chrome_y = 2. * (TAB_BORDER + grid_pad_y);
                    let max_grid_w = (window_width - 2. * popup_margin - chrome_x).max(1.);
                    let avail_side_h = if at_bottom {
                        anchor.y as f32 - point_height - popup_margin - chrome_y
                    } else {
                        window_height
                            - (anchor.y + anchor.height) as f32
                            - point_height
                            - popup_margin
                            - chrome_y
                    };
                    let max_grid_h = avail_side_h
                        .min(window_height * 0.72 - chrome_y)
                        .max(grid_row_h);

                    let min_col_w = (cell_width * 14.).round();
                    let max_col_w = (cell_width * 26.).round();
                    let preferred_col_w = max_inline_item_width.clamp(min_col_w, max_col_w);

                    let plan = tabgrouppopup::plan_popup_grid(
                        group_entries.len(),
                        max_grid_w,
                        max_grid_h,
                        grid_row_h,
                        col_gap,
                        row_gap,
                        footer_h,
                        min_col_w,
                        preferred_col_w,
                    );
                    let active_row = group_entries
                        .iter()
                        .position(|(_, active, _)| *active)
                        .map(|idx| idx / plan.cols);
                    let scroll_row = if let Some(modal) = self.get_modal() {
                        if let Some(popup) = modal.downcast_ref::<tabgrouppopup::TabGroupPopup>() {
                            popup.resolve_scroll_row(
                                plan.max_scroll_row,
                                active_row,
                                plan.visible_rows,
                            )
                        } else {
                            0
                        }
                    } else {
                        0
                    };

                    let cell_corners = look.grid_cell_corners(cell_height);
                    let cell_content_w = (plan.cell_width - 2. * cell_pad_x).max(1.);
                    let grid_hint_gap = Dimension::Pixels((cell_width * 0.35).round().max(4.));
                    let grid_inner_w =
                        plan.cols as f32 * plan.cell_width + (plan.cols - 1) as f32 * col_gap;
                    let active_tab_colors = colors.active_tab();
                    let hover_bg_lift =
                        |base: LinearRgba| lift_contrast(base, base, hover_fg, 1.15);

                    let mut row_elements = Vec::with_capacity(plan.visible_rows + 1);
                    let first_row = scroll_row;
                    let last_row = (scroll_row + plan.visible_rows).min(plan.total_rows);
                    for row_idx in first_row..last_row {
                        let mut cells = Vec::with_capacity(plan.cols);
                        for col_idx in 0..plan.cols {
                            let item_idx = row_idx * plan.cols + col_idx;
                            let right_gap = if col_idx + 1 < plan.cols {
                                Dimension::Pixels(col_gap)
                            } else {
                                Dimension::Pixels(0.)
                            };
                            let Some((tab_idx, active, entry)) = group_entries.get(item_idx) else {
                                continue;
                            };
                            let painted = paint_title(
                                &entry.title,
                                style.title_background_paints,
                                !*active || style.active_tab_title_background,
                            );
                            let raw_bg_attr = painted
                                .get_cell(0)
                                .map(|c| c.attrs().background())
                                .filter(|col| *col != ColorAttribute::Default);
                            let bg_color =
                                raw_bg_attr.map(|col| palette.resolve_bg(col).to_linear());
                            let fg_color =
                                painted
                                    .get_cell(0)
                                    .and_then(|c| match c.attrs().foreground() {
                                        ColorAttribute::Default => None,
                                        col => Some(palette.resolve_fg(col).to_linear()),
                                    });

                            let (cell_bg, cell_fg, cell_hover) = if *active {
                                let bg = bg_color
                                    .unwrap_or_else(|| active_tab_colors.bg_color.to_linear());
                                let fg = fg_color.unwrap_or_else(|| {
                                    let base = active_tab_colors.fg_color.to_linear();
                                    if bg_color.is_some() {
                                        lift_contrast(base, bg, base, 7.0)
                                    } else {
                                        base
                                    }
                                });
                                (bg, fg, None)
                            } else {
                                let bg = bg_color.unwrap_or(popup_cell_bg);
                                let fg = fg_color.unwrap_or_else(|| popup_sibling_fg(bg, hover_fg));
                                let hbg = hover_bg_lift(bg);
                                let hfg = lift_contrast(hover_fg, hbg, hover_fg, 9.0);
                                (
                                    bg,
                                    fg,
                                    Some(ElementColors {
                                        border: BorderColor::new(hbg),
                                        bg: hbg.into(),
                                        text: hfg.into(),
                                    }),
                                )
                            };

                            let (hint_elem, hint_w) = match hints.get(item_idx) {
                                Some(&hint) => {
                                    let el = make_hint_elem(hint, *tab_idx, cell_bg, grid_hint_gap);
                                    let w =
                                        self.compute_element(&popup_context, &el)?.bounds.width();
                                    (Some(el), w)
                                }
                                None => (None, 0.),
                            };
                            let title_budget = (cell_content_w - hint_w - 2.).max(1.);

                            // Fit title cleanly with an ellipsis inside the cell budget.
                            let mut fitted_line = {
                                let full_el = Element::with_line(&font, &painted, palette);
                                let full_w = self
                                    .compute_element(&popup_context, &full_el)?
                                    .bounds
                                    .width();
                                if full_w <= title_budget || painted.len() <= 2 {
                                    painted.into_owned()
                                } else {
                                    let (mut lo, mut hi) = (2usize, painted.len());
                                    while hi - lo > 1 {
                                        let mid = (lo + hi) / 2;
                                        let cand = truncate_line_to_cells(&painted, mid);
                                        let cand_w = self
                                            .compute_element(
                                                &popup_context,
                                                &Element::with_line(&font, &cand, palette),
                                            )?
                                            .bounds
                                            .width();
                                        if cand_w <= title_budget {
                                            lo = mid;
                                        } else {
                                            hi = mid;
                                        }
                                    }
                                    truncate_line_to_cells(&painted, lo)
                                }
                            };
                            // Clear cell-uniform background from title runs so the
                            // tile's own fill and hover fill paint edge to edge.
                            if let Some(bg_attr) = raw_bg_attr {
                                for cell in fitted_line.cells_mut_for_attr_changes_only() {
                                    if cell.attrs().background() == bg_attr {
                                        cell.attrs_mut().set_background(ColorAttribute::Default);
                                    }
                                }
                            }

                            // Flatten Element::with_line's text runs directly into
                            // the cell so each run inherits cell_elem's text and
                            // hover_colors (box_model inherits only one level).
                            let mut cell_children = Vec::with_capacity(4);
                            if let Some(hint_el) = hint_elem {
                                cell_children.push(hint_el);
                            }
                            if let ElementContent::Children(runs) =
                                Element::with_line(&font, &fitted_line, palette).content
                            {
                                for run in runs {
                                    cell_children.push(run.vertical_align(VerticalAlign::Middle));
                                }
                            }
                            if cell_children.is_empty() {
                                cell_children.push(
                                    Element::new(&font, ElementContent::Text(String::new()))
                                        .vertical_align(VerticalAlign::Middle),
                                );
                            }
                            let mut cell_elem =
                                Element::new(&font, ElementContent::Children(cell_children))
                                    .item_type(UIItemType::TabGroupPopup(Some(*tab_idx)))
                                    .min_width(Some(Dimension::Pixels(cell_content_w)))
                                    .max_width(Some(Dimension::Pixels(plan.cell_width)))
                                    .min_height(Some(Dimension::Pixels(cell_content_h)))
                                    .margin(BoxDimension {
                                        left: Dimension::Pixels(0.),
                                        right: right_gap,
                                        top: Dimension::Pixels(0.),
                                        bottom: Dimension::Pixels(0.),
                                    })
                                    .padding(BoxDimension {
                                        left: Dimension::Pixels(cell_pad_x),
                                        right: Dimension::Pixels(cell_pad_x),
                                        top: Dimension::Pixels(cell_pad_y),
                                        bottom: Dimension::Pixels(cell_pad_y),
                                    })
                                    .border(BoxDimension::new(Dimension::Pixels(0.)))
                                    .border_corners(cell_corners.clone())
                                    .colors(ElementColors {
                                        border: BorderColor::new(cell_bg),
                                        bg: cell_bg.into(),
                                        text: cell_fg.into(),
                                    })
                                    .hover_colors(cell_hover);
                            if *active {
                                cell_elem = look.mark_grid_cell(
                                    cell_elem,
                                    &font,
                                    cell_height,
                                    marker_color,
                                    cell_pad_x,
                                    cell_pad_y,
                                    plan.cell_width,
                                );
                            } else if marked == group.ids.get(item_idx).copied() {
                                cell_elem = look.surround_grid_cell(
                                    cell_elem,
                                    &font,
                                    cell_height,
                                    marked_ring_color,
                                    PixelDimension {
                                        left: ring_w,
                                        right: ring_w,
                                        top: ring_w,
                                        bottom: ring_w,
                                    },
                                    cell_pad_x,
                                    cell_pad_y,
                                    plan.cell_width,
                                );
                            }
                            cells.push(cell_elem);
                        }
                        let bottom_gap = if row_idx + 1 < last_row || plan.max_scroll_row > 0 {
                            Dimension::Pixels(row_gap)
                        } else {
                            Dimension::Pixels(0.)
                        };
                        row_elements.push(
                            Element::new(&font, ElementContent::Children(cells))
                                .display(DisplayType::Block)
                                .margin(BoxDimension {
                                    left: Dimension::Pixels(0.),
                                    right: Dimension::Pixels(0.),
                                    top: Dimension::Pixels(0.),
                                    bottom: bottom_gap,
                                }),
                        );
                    }

                    if plan.max_scroll_row > 0 {
                        let above_n = first_row * plan.cols;
                        let below_n = group_entries.len().saturating_sub(last_row * plan.cols);
                        let mut parts = vec![];
                        if above_n > 0 {
                            parts.push(format!("\u{2191} {above_n} above"));
                        }
                        if below_n > 0 {
                            parts.push(format!("\u{2193} {below_n} more"));
                        }
                        parts.push("scroll / \u{2191}\u{2193}".to_string());
                        let footer_fg = lift_contrast(
                            colors.inactive_tab().fg_color.to_linear(),
                            popup_bg,
                            hover_fg,
                            5.5,
                        );
                        row_elements.push(
                            Element::new(&font, ElementContent::Text(parts.join("  \u{00b7}  ")))
                                .display(DisplayType::Block)
                                .item_type(UIItemType::TabGroupPopup(None))
                                .max_width(Some(Dimension::Pixels(grid_inner_w)))
                                .padding(BoxDimension {
                                    left: Dimension::Pixels(cell_pad_x),
                                    right: Dimension::Pixels(cell_pad_x),
                                    top: Dimension::Pixels(cell_pad_y),
                                    bottom: Dimension::Pixels(0.),
                                })
                                .colors(ElementColors {
                                    border: BorderColor::default(),
                                    bg: popup_bg.into(),
                                    text: footer_fg.into(),
                                }),
                        );
                    }

                    let inner_popup = Element::new(&font, ElementContent::Children(row_elements))
                        .vertical_align(VerticalAlign::Top)
                        .padding(BoxDimension {
                            left: Dimension::Pixels(grid_pad_x),
                            right: Dimension::Pixels(grid_pad_x),
                            top: Dimension::Pixels(grid_pad_y),
                            bottom: Dimension::Pixels(grid_pad_y),
                        })
                        .border(BoxDimension::new(Dimension::Pixels(0.)))
                        .border_corners(look.grid_popup_corners_inset(cell_height, TAB_BORDER))
                        .colors(ElementColors {
                            border: BorderColor::new(popup_bg),
                            bg: popup_bg.into(),
                            text: bar_colors.text.clone(),
                        });
                    let popup_box =
                        Element::new(&font, ElementContent::Children(vec![inner_popup]))
                            .item_type(UIItemType::TabGroupPopup(None))
                            .vertical_align(VerticalAlign::Middle)
                            .padding(BoxDimension::new(Dimension::Pixels(TAB_BORDER)))
                            .border(BoxDimension::new(Dimension::Pixels(0.)))
                            .border_corners(look.grid_popup_corners(cell_height))
                            .colors(ElementColors {
                                border: BorderColor::new(popup_border),
                                bg: popup_border.into(),
                                text: bar_colors.text.clone(),
                            });
                    (popup_box, corner_run.max(cell_height / 2.))
                };

                let mut boxed = self.compute_element(&popup_context, &popup_box)?;
                let item = euclid::rect(
                    anchor.x as f32,
                    anchor.y as f32,
                    anchor.width as f32,
                    anchor.height as f32,
                );
                let origin = tabgrouppopup::popup_origin(
                    item,
                    boxed.bounds.size.to_untyped(),
                    window_width,
                    at_bottom,
                    point_height,
                    popup_margin,
                );
                boxed.translate(euclid::vec2(origin.x, origin.y));
                let point = Element::new(
                    &font,
                    ElementContent::Poly {
                        line_width: metrics.underline_height.max(1),
                        poly: SizedPoly {
                            poly: if at_bottom {
                                TAB_GROUP_POINT_DOWN
                            } else {
                                TAB_GROUP_POINT_UP
                            },
                            width: Dimension::Pixels(point_width),
                            height: Dimension::Pixels(point_height),
                        },
                    },
                )
                .colors(ElementColors {
                    border: BorderColor::default(),
                    bg: LinearRgba::TRANSPARENT.into(),
                    text: popup_border.into(),
                });
                let mut point = self.compute_element(&popup_context, &point)?;
                let point_x = tabgrouppopup::point_x(
                    item,
                    origin.x,
                    boxed.bounds.width(),
                    point_width,
                    pointer_inset,
                );
                let point_y = if at_bottom {
                    origin.y + boxed.bounds.height() - 1.
                } else {
                    origin.y - point_height + 1.
                };
                point.translate(euclid::vec2(point_x, point_y));
                Some(vec![boxed, point])
            }
            None => None,
        };

        Ok((computed, fit_report, popup))
    }

    pub fn paint_fancy_tab_bar(&self) -> anyhow::Result<Vec<UIItem>> {
        let computed = self.fancy_tab_bar.as_ref().ok_or_else(|| {
            anyhow::anyhow!("paint_fancy_tab_bar called but fancy_tab_bar is None")
        })?;
        let ui_items = computed.ui_items();

        let gl_state = self.render_state.as_ref().unwrap();
        self.render_element(&computed, gl_state, None)?;

        Ok(ui_items)
    }
}

fn make_x_button(
    font: &Rc<LoadedFont>,
    metrics: &RenderMetrics,
    colors: &TabBarColors,
    tab_idx: usize,
    active: bool,
) -> Element {
    Element::new(
        &font,
        ElementContent::Poly {
            line_width: metrics.underline_height.max(2),
            poly: SizedPoly {
                poly: X_BUTTON,
                width: Dimension::Pixels(metrics.cell_size.height as f32 / 2.),
                height: Dimension::Pixels(metrics.cell_size.height as f32 / 2.),
            },
        },
    )
    // Ensure that we draw our background over the
    // top of the rest of the tab contents
    .zindex(1)
    .vertical_align(VerticalAlign::Middle)
    .float(Float::Right)
    .item_type(UIItemType::CloseTab(tab_idx))
    .hover_colors({
        let inactive_tab_hover = colors.inactive_tab_hover();
        let active_tab = colors.active_tab();

        Some(ElementColors {
            border: BorderColor::default(),
            bg: (if active {
                inactive_tab_hover.bg_color
            } else {
                active_tab.bg_color
            })
            .to_linear()
            .into(),
            text: (if active {
                inactive_tab_hover.fg_color
            } else {
                active_tab.fg_color
            })
            .to_linear()
            .into(),
        })
    })
    .padding(BoxDimension {
        left: Dimension::Cells(0.25),
        right: Dimension::Cells(0.25),
        top: Dimension::Cells(0.25),
        bottom: Dimension::Cells(0.25),
    })
    .margin(BoxDimension {
        left: Dimension::Cells(0.5),
        right: Dimension::Cells(0.),
        top: Dimension::Cells(0.),
        bottom: Dimension::Cells(0.),
    })
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn fill_rows_fills_each_row_before_the_next() {
        let (ranges, fits) = fill_rows(&[3., 3., 3., 3.], &[7., 7., 7.], 2);
        assert_eq!(ranges, vec![0..2, 2..4]);
        assert!(fits);
    }

    #[test]
    fn fill_rows_puts_what_does_not_fit_on_the_last_row() {
        let (ranges, fits) = fill_rows(&[3., 3., 3., 3., 3.], &[7., 7.], 2);
        assert_eq!(ranges, vec![0..2, 2..5]);
        assert!(!fits);
    }

    #[test]
    fn fill_rows_gives_every_row_at_least_one_item() {
        let (ranges, fits) = fill_rows(&[9., 1.], &[5., 5.], 2);
        assert_eq!(ranges, vec![0..1, 1..2]);
        assert!(fits);
    }

    #[test]
    fn fit_titles_cuts_only_as_far_as_the_rows_need() {
        // Each tab is as wide as its cut in cells, capped by its own length.
        let lens = [10usize, 10, 4, 4];
        let widths_at = |cells: usize| -> anyhow::Result<Vec<f32>> {
            Ok(lens.iter().map(|&len| len.min(cells) as f32).collect())
        };
        let caps = vec![14.; FIT_ROWS_LIMIT];
        // In full the tabs need 3 rows (10 | 10 4 | 4); cut to the floor of 3
        // they need 1 (3 3 3 3). On 2 rows the widest cut that fits is 7
        // (7 7 | 4 4); at 8 the second 8 no longer fits beside the first.
        let fit = fit_titles(widths_at, &caps, 2, 3, 10).unwrap();
        assert_eq!(fit, (7, Some(1), Some(3)));
    }

    #[test]
    fn fit_titles_keeps_every_title_in_full_when_they_fit() {
        let widths_at = |cells: usize| -> anyhow::Result<Vec<f32>> {
            Ok([5usize, 5]
                .iter()
                .map(|&len| len.min(cells) as f32)
                .collect())
        };
        let fit = fit_titles(widths_at, &vec![14.; FIT_ROWS_LIMIT], 1, 3, 5).unwrap();
        assert_eq!(fit, (5, Some(1), Some(1)));
    }

    #[test]
    fn fit_titles_open_keeps_the_drawn_bar_inside_its_rows() {
        // Six items, each 10 px plus a pixel per title cell, in rows 100 px
        // wide; the second item opens to `open` times its folded width.
        let caps = [100.; 8];
        let widths_at = |cells: usize| Ok(vec![10. + cells as f32; 6]);
        let open_at = |open: f32| move |cells: usize| Ok(Some(open * (10. + cells as f32)));
        let drawn = |cells: usize, open: Option<f32>| {
            let mut widths = vec![10. + cells as f32; 6];
            if let Some(open) = open {
                widths[1] = open * (10. + cells as f32);
            }
            widths
        };

        // Folded, every title fits in full in two rows; opened at twice its
        // width with titles in full, it does not.
        assert_eq!(
            fit_titles(widths_at, &caps, 2, 10, 20).unwrap(),
            (20, Some(2), Some(2))
        );
        assert!(!fill_rows(&drawn(20, Some(2.)), &caps, 2).1);

        // So it opens with titles cut, and full titles take a third row.
        let fit = fit_titles_open(widths_at, open_at(2.), Some(1), &caps, 2, 10, 20).unwrap();
        assert!(fit.0 < 20);
        assert_eq!((fit.1, fit.2, fit.3), (Some(2), Some(3), true));

        // Five times its width it cannot open in two rows even at the floor:
        // it stays folded with titles in full, and opens from three rows.
        assert_eq!(
            fit_titles_open(widths_at, open_at(5.), Some(1), &caps, 2, 10, 20).unwrap(),
            (20, Some(2), Some(2), false)
        );
        assert!(
            fit_titles_open(widths_at, open_at(5.), Some(1), &caps, 3, 10, 20)
                .unwrap()
                .3
        );

        // Whatever opens, the bar as drawn fits whenever the rows are at
        // least the fewest it reports, and that is never more than folded.
        for open in [1.5, 2., 3., 5.] {
            for rows in 1..=6 {
                let (cut, rows_min, _, opens) =
                    fit_titles_open(widths_at, open_at(open), Some(1), &caps, rows, 10, 20)
                        .unwrap();
                assert!(rows_min <= Some(2), "{}x", open);
                if Some(rows) >= rows_min {
                    let widths = drawn(cut, opens.then_some(open));
                    assert!(
                        fill_rows(&widths, &caps, rows).1,
                        "{}x, {} rows",
                        open,
                        rows
                    );
                }
            }
        }

        // An item that cannot open is fitted folded.
        assert_eq!(
            fit_titles_open(widths_at, |_| Ok(None), Some(1), &caps, 2, 10, 20).unwrap(),
            (20, Some(2), Some(2), false)
        );
    }

    const WIDTH: DimensionContext = DimensionContext {
        dpi: 144.,
        pixel_max: 3840.,
        pixel_cell: 21.,
    };
    const HEIGHT: DimensionContext = DimensionContext {
        dpi: 144.,
        pixel_max: 2160.,
        pixel_cell: 27.,
    };

    fn look(style: FancyTabBarStyle, is_bottom: bool) -> TabLook {
        TabLook::new(&style, is_bottom, WIDTH, HEIGHT)
    }

    fn pixels(b: BoxDimension) -> PixelDimension {
        PixelDimension {
            left: b.left.evaluate_as_pixels(WIDTH),
            right: b.right.evaluate_as_pixels(WIDTH),
            top: b.top.evaluate_as_pixels(HEIGHT),
            bottom: b.bottom.evaluate_as_pixels(HEIGHT),
        }
    }

    fn sides(left: f32, right: f32, top: f32, bottom: f32) -> PixelDimension {
        PixelDimension {
            left,
            right,
            top,
            bottom,
        }
    }

    /// The corners the tab arms built before the style existed.
    fn rounded_before(active: bool, is_bottom: bool) -> Corners {
        let round = |poly| SizedPoly {
            width: Dimension::Cells(0.5),
            height: Dimension::Cells(0.5),
            poly,
        };
        let near = if active {
            SizedPoly::none()
        } else {
            SizedPoly {
                width: Dimension::Cells(0.),
                height: Dimension::Cells(0.33),
                poly: &[],
            }
        };
        if is_bottom {
            Corners {
                top_left: near,
                top_right: near,
                bottom_left: round(BOTTOM_LEFT_ROUNDED_CORNER),
                bottom_right: round(BOTTOM_RIGHT_ROUNDED_CORNER),
            }
        } else {
            Corners {
                top_left: round(TOP_LEFT_ROUNDED_CORNER),
                top_right: round(TOP_RIGHT_ROUNDED_CORNER),
                bottom_left: near,
                bottom_right: near,
            }
        }
    }

    #[test]
    fn default_style_draws_the_tab_as_before() {
        for is_bottom in [true, false] {
            let look = look(FancyTabBarStyle::default(), is_bottom);
            assert_eq!(pixels(look.padding()), sides(10., 10., 6., 6.));
            let gap = (0.2f32 * 27.).floor();
            assert_eq!(
                pixels(look.margin()),
                if is_bottom {
                    sides(0., 0., 0., gap)
                } else {
                    sides(0., 0., gap, 0.)
                }
            );
            assert_eq!(
                look.vertical_align(),
                if is_bottom {
                    VerticalAlign::Top
                } else {
                    VerticalAlign::Bottom
                }
            );
            for active in [true, false] {
                assert_eq!(
                    look.corners(active, look.height),
                    Some(rounded_before(active, is_bottom))
                );
            }
            assert_eq!(look.marker_split(), None);
        }
    }

    #[test]
    fn pill_rounds_every_corner_to_half_the_height() {
        let look = look(
            FancyTabBarStyle {
                tab_shape: TabShape::Pill,
                ..Default::default()
            },
            true,
        );
        let corners = look.corners(false, 40.).unwrap();
        for corner in [
            corners.top_left,
            corners.top_right,
            corners.bottom_left,
            corners.bottom_right,
        ] {
            assert_eq!(corner.width, Dimension::Pixels(20.));
            assert_eq!(corner.height, Dimension::Pixels(20.));
        }
        assert_eq!(corners.top_left.poly, TOP_LEFT_ROUNDED_CORNER);
        assert_eq!(corners.bottom_right.poly, BOTTOM_RIGHT_ROUNDED_CORNER);
    }

    #[test]
    fn slant_cuts_opposite_corners_over_the_full_height() {
        let look = look(
            FancyTabBarStyle {
                tab_shape: TabShape::Slant,
                ..Default::default()
            },
            true,
        );
        let corners = look.corners(true, 40.).unwrap();
        let run = Dimension::Pixels(10.);
        assert_eq!(corners.top_left.poly, TOP_LEFT_SLANT_CORNER);
        assert_eq!(corners.bottom_right.poly, BOTTOM_RIGHT_SLANT_CORNER);
        for cut in [corners.top_left, corners.bottom_right] {
            assert_eq!((cut.width, cut.height), (run, Dimension::Pixels(40.)));
        }
        for uncut in [corners.top_right, corners.bottom_left] {
            assert_eq!((uncut.width, uncut.height), (run, Dimension::Pixels(0.)));
        }
    }

    #[test]
    fn square_has_no_corners() {
        let look = look(
            FancyTabBarStyle {
                tab_shape: TabShape::Square,
                ..Default::default()
            },
            true,
        );
        assert_eq!(look.corners(true, 40.), None);
    }

    #[test]
    fn a_marker_keeps_the_tab_its_size() {
        for (marker, expected_outer) in [
            (TabMarker::TopLine, sides(0., 0., 2., 0.)),
            (TabMarker::BottomLine, sides(0., 0., 0., 2.)),
            (TabMarker::Ring, sides(2., 2., 2., 2.)),
        ] {
            let look = look(
                FancyTabBarStyle {
                    active_tab_marker: marker,
                    ..Default::default()
                },
                true,
            );
            let (outer, inner) = look.marker_split().unwrap();
            assert_eq!(outer, expected_outer, "{marker:?}");
            assert_eq!(
                sides(
                    outer.left + inner.left,
                    outer.right + inner.right,
                    outer.top + inner.top,
                    outer.bottom + inner.bottom,
                ),
                pixels(look.padding()),
                "{marker:?}"
            );
        }
    }

    #[test]
    fn middle_drops_the_far_edge_gap_and_keeps_the_tab_gap() {
        let look = look(
            FancyTabBarStyle {
                tab_vertical_align: TabVerticalAlign::Middle,
                tab_gap: Dimension::Pixels(-3.),
                ..Default::default()
            },
            true,
        );
        assert_eq!(look.vertical_align(), VerticalAlign::Middle);
        assert_eq!(pixels(look.margin()), sides(0., -3., 0., 0.));
    }

    fn text(line: &Line) -> String {
        (0..line.len())
            .filter_map(|i| line.get_cell(i).map(|c| c.str().to_string()))
            .collect()
    }

    #[test]
    fn a_hint_takes_the_place_of_a_groups_numbers() {
        let seq = termwiz::surface::SEQ_ZERO;
        let plain = termwiz::cell::CellAttributes::default();
        let title = Line::from_text(" 3\u{2013}5: philemon ", &plain, seq, None);
        let fg = ColorAttribute::PaletteIndex(0);
        let bg = ColorAttribute::PaletteIndex(1);
        let hinted = hinted_title(&title, 6, 's', fg, bg);
        assert_eq!(text(&hinted), " s: philemon ");
        let hint = hinted.get_cell(1).unwrap();
        assert_eq!(
            (hint.attrs().foreground(), hint.attrs().background()),
            (fg, bg)
        );
        assert_eq!(
            hinted.get_cell(0).unwrap().attrs().background(),
            ColorAttribute::Default
        );
    }

    #[test]
    fn a_hint_with_no_numbers_to_replace_is_added_in_front_of_the_label() {
        let seq = termwiz::surface::SEQ_ZERO;
        let plain = termwiz::cell::CellAttributes::default();
        let title = Line::from_text(" philemon ", &plain, seq, None);
        let hinted = hinted_title(
            &title,
            1,
            'a',
            ColorAttribute::Default,
            ColorAttribute::Default,
        );
        assert_eq!(text(&hinted), " a: philemon ");
    }

    #[test]
    fn a_dimmed_title_loses_its_own_background_and_takes_the_dim_color() {
        let seq = termwiz::surface::SEQ_ZERO;
        let tint = ColorAttribute::PaletteIndex(2);
        let mut attrs = termwiz::cell::CellAttributes::default();
        attrs.set_background(tint);
        let title = Line::from_text(" 7: braid ", &attrs, seq, None);
        let dim = ColorAttribute::PaletteIndex(8);
        let dimmed = dimmed_title(&title, dim);
        assert_eq!(text(&dimmed), " 7: braid ");
        for i in 0..dimmed.len() {
            let cell = dimmed.get_cell(i).unwrap();
            assert_eq!(cell.attrs().foreground(), dim);
            assert_eq!(cell.attrs().background(), ColorAttribute::Default);
        }
    }

    #[test]
    fn hint_letters_follow_quick_select_alphabet() {
        assert_eq!(
            tabgrouppopup::hints("ASdf", 3)
                .into_iter()
                .collect::<String>(),
            "asd"
        );
    }

    #[test]
    fn a_title_background_paints_where_the_style_says() {
        let tint = ColorAttribute::TrueColorWithDefaultFallback(termwiz::color::SrgbaTuple(
            0.1, 0.2, 0.3, 1.0,
        ));
        let mut attrs = termwiz::cell::CellAttributes::default();
        attrs.set_background(tint);
        let title = Line::from_text(" 1: x ", &attrs, termwiz::surface::SEQ_ZERO, None);
        let colors = |line: &Line| {
            let cell = line.get_cell(1).unwrap();
            (cell.attrs().foreground(), cell.attrs().background())
        };

        let fill = paint_title(&title, TitleBackgroundPaint::Fill, true);
        assert!(matches!(fill, Cow::Borrowed(_)));
        assert_eq!(colors(&fill), (ColorAttribute::Default, tint));

        let text = paint_title(&title, TitleBackgroundPaint::Text, true);
        assert_eq!(colors(&text), (tint, ColorAttribute::Default));

        for paint in [TitleBackgroundPaint::Fill, TitleBackgroundPaint::Text] {
            let hidden = paint_title(&title, paint, false);
            assert_eq!(
                colors(&hidden),
                (ColorAttribute::Default, ColorAttribute::Default),
                "{paint:?}"
            );
        }

        let plain = Line::from_text(
            " 2: y ",
            &termwiz::cell::CellAttributes::default(),
            termwiz::surface::SEQ_ZERO,
            None,
        );
        assert!(matches!(
            paint_title(&plain, TitleBackgroundPaint::Text, true),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn group_margin_keeps_slant_nesting_within_cut_and_clamps_deeper_overlaps() {
        // Slant whose negative gap fits inside the slant cut keeps its native seam.
        let mut slant = FancyTabBarStyle::default();
        slant.tab_shape = TabShape::Slant;
        slant.tab_corner_size = Dimension::Cells(0.6);
        slant.tab_gap = Dimension::Cells(-0.5);
        let slant_look = look(slant, true);
        assert!(pixels(slant_look.margin()).right < 0.);
        assert_eq!(
            pixels(slant_look.group_margin()).right,
            pixels(slant_look.margin()).right
        );

        // Slant whose negative gap exceeds the slant cut clamps at -corner_x.
        let mut deep_slant = FancyTabBarStyle::default();
        deep_slant.tab_shape = TabShape::Slant;
        deep_slant.tab_corner_size = Dimension::Cells(0.6);
        deep_slant.tab_gap = Dimension::Cells(-0.9);
        let deep_look = look(deep_slant, true);
        assert_eq!(pixels(deep_look.group_margin()).right, -deep_look.corner_x);

        // Non-slant negative gap clamps to 1px clearance; positive gap passes through.
        let mut square = FancyTabBarStyle::default();
        square.tab_shape = TabShape::Square;
        square.tab_gap = Dimension::Cells(-0.3);
        let square_look = look(square, true);
        assert_eq!(pixels(square_look.group_margin()).right, 1.);

        let mut pill = FancyTabBarStyle::default();
        pill.tab_shape = TabShape::Pill;
        pill.tab_gap = Dimension::Cells(0.4);
        let pill_look = look(pill, true);
        assert_eq!(
            pixels(pill_look.group_margin()).right,
            pixels(pill_look.margin()).right
        );
    }

    #[test]
    fn neutral_group_palette_stays_cool_slate_and_outlines_bar_colored_groups() {
        let colors = TabBarColors::default();
        let dark_bar = config::RgbaColor::from((0x08, 0x07, 0x10)).to_linear();
        let ([l1, l2], outline) = neutral_group_palette(dark_bar);
        assert_eq!(stack_layer_colors(&colors, dark_bar), [l1, l2]);
        // Cool neutral slate: no purple dominance (r <= g < b) and distinct from bar bg.
        assert!(l1.0 <= l1.1 && l1.1 < l1.2);
        assert!(l2.0 <= l2.1 && l2.1 < l2.2);
        assert_ne!(l1, dark_bar);
        assert_ne!(l1, l2);

        // Bar-colored untinted group gets the cool-slate outline; tinted or filled tabs do not.
        assert_eq!(
            inactive_group_outline(false, dark_bar, dark_bar, &colors),
            Some(outline)
        );
        assert_eq!(
            inactive_group_outline(false, colors.background().to_linear(), dark_bar, &colors),
            Some(outline)
        );
        let tinted_bg = config::RgbaColor::from((0x15, 0x30, 0x1F)).to_linear();
        assert_eq!(
            inactive_group_outline(true, tinted_bg, dark_bar, &colors),
            None
        );
        assert_eq!(
            inactive_group_outline(true, dark_bar, dark_bar, &colors),
            None
        );
        assert_eq!(
            inactive_group_outline(false, tinted_bg, dark_bar, &colors),
            None
        );

        // Light bar gets its own cool-slate palette distinct from dark bar's.
        let light_bar = config::RgbaColor::from((0xF2, 0xF2, 0xF5)).to_linear();
        let ([ll1, _], _) = neutral_group_palette(light_bar);
        assert_ne!(ll1, l1);
    }

    #[test]
    fn deck_layer_colors_shows_secondary_or_primary_first_when_active_drops_tint() {
        let color = |hex: &str| hex.parse::<termwiz::color::SrgbaTuple>().unwrap();
        let red = color("#C93058");
        let green = color("#289171");
        let gold = color("#AB8B2E");
        let purple = color("#8552D6");
        let neutral = [color("#2A2E3E").to_linear(), color("#1B1E29").to_linear()];

        // Idle: two neutral cards.
        assert_eq!(deck_layer_colors(&[], true, neutral), neutral);
        assert_eq!(deck_layer_colors(&[], false, neutral), neutral);

        // Single-status inactive (face shows primary): two neutral cards.
        assert_eq!(deck_layer_colors(&[green], true, neutral), neutral);

        // Single-status active where face drops tint: primary moves to deck 1.
        assert_eq!(
            deck_layer_colors(&[green], false, neutral),
            [green.to_linear(), neutral[1]]
        );

        // Two-status inactive: secondary on deck 1, deeper neutral on deck 2.
        assert_eq!(
            deck_layer_colors(&[green, purple], true, neutral),
            [purple.to_linear(), neutral[1]]
        );

        // Two-status active where face drops tint: primary then secondary.
        assert_eq!(
            deck_layer_colors(&[green, purple], false, neutral),
            [green.to_linear(), purple.to_linear()]
        );

        // Three-status inactive and active: always two trailing cards so
        // highlighting a folder never changes its width.
        assert_eq!(
            deck_layer_colors(&[red, green, gold], true, neutral),
            [green.to_linear(), gold.to_linear()]
        );
        assert_eq!(
            deck_layer_colors(&[red, green, gold], false, neutral),
            [red.to_linear(), green.to_linear()]
        );

        // Four-status inactive and active: stays capped at two trailing cards.
        assert_eq!(
            deck_layer_colors(&[red, green, gold, purple], true, neutral),
            [green.to_linear(), gold.to_linear()]
        );
        assert_eq!(
            deck_layer_colors(&[red, green, gold, purple], false, neutral),
            [red.to_linear(), green.to_linear()]
        );
    }

    #[test]
    fn outline_shell_keeps_size_and_concentric_inset_corners_for_every_shape() {
        // Pill: concentric inner radius (H/2 - 1), exact outer size preserved.
        let pill = look(
            FancyTabBarStyle {
                tab_shape: TabShape::Pill,
                tab_padding_x: Dimension::Cells(0.8),
                tab_padding_y: Dimension::Cells(0.15),
                ..Default::default()
            },
            true,
        );
        let (outer, inner) = pill.outline_split(pill.height, pill.padding_x, pill.padding_y);
        assert_eq!(outer, sides(TAB_BORDER, TAB_BORDER, TAB_BORDER, TAB_BORDER));
        assert_eq!(
            sides(
                outer.left + inner.left,
                outer.right + inner.right,
                outer.top + inner.top,
                outer.bottom + inner.bottom,
            ),
            sides(
                pill.padding_x + TAB_BORDER,
                pill.padding_x + TAB_BORDER,
                pill.padding_y + TAB_BORDER,
                pill.padding_y + TAB_BORDER,
            )
        );
        let outer_c = pill.corners(false, 38.).unwrap();
        let inner_c = pill.inset_corners(false, 38., TAB_BORDER).unwrap();
        assert_eq!(outer_c.top_left.width, Dimension::Pixels(19.));
        assert_eq!(inner_c.top_left.width, Dimension::Pixels(18.));
        assert_eq!(inner_c.bottom_right.height, Dimension::Pixels(18.));
        assert_eq!(
            pill.popup_corners_inset(48., TAB_BORDER)
                .unwrap()
                .top_left
                .width,
            Dimension::Pixels(23.)
        );

        // Square with 0px horizontal padding (statusline) keeps exact width.
        let square = look(
            FancyTabBarStyle {
                tab_shape: TabShape::Square,
                tab_padding_x: Dimension::Pixels(0.),
                tab_padding_y: Dimension::Cells(0.2),
                ..Default::default()
            },
            true,
        );
        let (sq_outer, sq_inner) =
            square.outline_split(square.height, square.padding_x, square.padding_y);
        assert_eq!(
            sq_outer,
            sides(TAB_BORDER, TAB_BORDER, TAB_BORDER, TAB_BORDER)
        );
        assert_eq!(sq_inner.left, 0.);
        assert_eq!(sq_outer.left + sq_inner.left, TAB_BORDER);
        assert_eq!(square.inset_corners(false, square.height, TAB_BORDER), None);

        // Rounded: inner corner radii shrink by TAB_BORDER on both axes.
        let rounded = look(FancyTabBarStyle::default(), true);
        let r_inner = rounded
            .inset_corners(false, rounded.height, TAB_BORDER)
            .unwrap();
        assert_eq!(
            r_inner.bottom_left.width,
            Dimension::Pixels(rounded.corner_x - TAB_BORDER)
        );
        assert_eq!(
            r_inner.bottom_left.height,
            Dimension::Pixels(rounded.corner_y - TAB_BORDER)
        );
        assert_eq!(r_inner.top_left, SizedPoly::none());
        let r_popup = rounded.popup_corners_inset(48., TAB_BORDER).unwrap();
        assert_eq!(
            r_popup.top_left.width,
            Dimension::Pixels(rounded.corner_x - TAB_BORDER)
        );
        assert_eq!(
            r_popup.bottom_right.height,
            Dimension::Pixels(rounded.corner_y - TAB_BORDER)
        );

        // Slant: outer horizontal pad clears both angled ends without growing the tab.
        let slant = look(
            FancyTabBarStyle {
                tab_shape: TabShape::Slant,
                tab_corner_size: Dimension::Cells(0.6),
                tab_padding_x: Dimension::Cells(0.9),
                tab_padding_y: Dimension::Cells(0.2),
                ..Default::default()
            },
            true,
        );
        let h = slant.height;
        let (sl_outer, sl_inner) = slant.outline_split(h, slant.padding_x, slant.padding_y);
        assert_eq!(sl_outer.left + sl_inner.left, slant.padding_x + TAB_BORDER);
        let sl_c = slant.inset_corners(false, h, TAB_BORDER).unwrap();
        let inner_run = sl_c.top_left.width.evaluate_as_pixels(WIDTH);
        assert_eq!(sl_c.top_left.height, Dimension::Pixels(h - 2. * TAB_BORDER));
        // Outer left diagonal at y = TAB_BORDER and y = h - TAB_BORDER stays strictly
        // to the left of the inner parallelogram's left edge.
        let outer_at_top = slant.corner_x * (1. - TAB_BORDER / h);
        let outer_at_bottom = slant.corner_x * (TAB_BORDER / h);
        assert!(sl_outer.left + inner_run > outer_at_top);
        assert!(sl_outer.left > outer_at_bottom);
    }

    #[test]
    fn tab_bar_fit_layout_changed_detects_row_and_item_transitions_only() {
        let base = TabBarFit {
            rows: 2,
            rows_min: Some(2),
            rows_full: Some(3),
            title_width: 18,
            tabs_per_row: vec![10, 8],
        };
        assert!(!tab_bar_fit_layout_changed(None, None));
        assert!(tab_bar_fit_layout_changed(None, Some(&base)));
        assert!(!tab_bar_fit_layout_changed(Some(&base), None));
        assert!(!tab_bar_fit_layout_changed(Some(&base), Some(&base)));

        // Cosmetic width/rows_full shifts do not schedule extra status ticks.
        let title_shifted = TabBarFit {
            title_width: 16,
            rows_full: Some(4),
            ..base.clone()
        };
        assert!(!tab_bar_fit_layout_changed(
            Some(&base),
            Some(&title_shifted)
        ));

        // Row count, minimum rows, or total item count changes do notify.
        let rows_changed = TabBarFit {
            rows: 3,
            ..base.clone()
        };
        assert!(tab_bar_fit_layout_changed(Some(&base), Some(&rows_changed)));

        let rows_min_changed = TabBarFit {
            rows_min: Some(3),
            ..base.clone()
        };
        assert!(tab_bar_fit_layout_changed(
            Some(&base),
            Some(&rows_min_changed)
        ));

        let items_changed = TabBarFit {
            tabs_per_row: vec![10, 7],
            ..base.clone()
        };
        assert!(tab_bar_fit_layout_changed(
            Some(&base),
            Some(&items_changed)
        ));
    }

    #[test]
    fn popup_chrome_and_tinted_text_meet_contrast_on_dark_and_light_bars() {
        let mut colors = TabBarColors::default();
        colors.inactive_tab = Some(config::TabBarColor {
            bg_color: config::RgbaColor::from((0x0E, 0x0B, 0x15)),
            fg_color: config::RgbaColor::from((0x8E, 0x86, 0xA6)),
            ..Default::default()
        });
        colors.inactive_tab_hover = Some(config::TabBarColor {
            bg_color: config::RgbaColor::from((0x16, 0x10, 0x1F)),
            fg_color: config::RgbaColor::from((0xDC, 0xD4, 0xF9)),
            ..Default::default()
        });
        colors.active_tab = Some(config::TabBarColor {
            bg_color: config::RgbaColor::from((0x9B, 0x1C, 0x54)),
            fg_color: config::RgbaColor::from((0xFF, 0xF8, 0xFF)),
            ..Default::default()
        });

        // Dark bar: previously border (#16101F vs #080710) was ~1.08:1.
        let dark_bar = config::RgbaColor::from((0x08, 0x07, 0x10)).to_linear();
        let (pop_bg, pop_border, pop_cell) = popup_chrome_colors(dark_bar, &colors);
        assert!(contrast_ratio(pop_bg, dark_bar) >= 1.08);
        assert!(contrast_ratio(pop_cell, pop_bg) >= 1.06);
        assert!(contrast_ratio(pop_border, dark_bar) >= 2.75);
        assert!(contrast_ratio(pop_border, pop_bg) >= 2.45);

        // Tinted inactive text lifts low-contrast fills (#0d3242 was 3.94:1) to >= 7.0:1.
        let quiet_tint = config::RgbaColor::from((0x0D, 0x32, 0x42)).to_linear();
        let stop_tint = config::RgbaColor::from((0x15, 0x30, 0x1F)).to_linear();
        let inact_fg = colors.inactive_tab().fg_color.to_linear();
        let hover_fg = colors.inactive_tab_hover().fg_color.to_linear();
        assert!(contrast_ratio(inact_fg, quiet_tint) < 4.5);
        assert!(
            contrast_ratio(
                tinted_inactive_fg(quiet_tint, inact_fg, hover_fg),
                quiet_tint
            ) >= 6.95
        );
        assert!(
            contrast_ratio(tinted_inactive_fg(stop_tint, inact_fg, hover_fg), stop_tint) >= 6.95
        );
        assert!(contrast_ratio(popup_sibling_fg(quiet_tint, hover_fg), quiet_tint) >= 6.95);

        // Light bar: adapts cleanly in the opposite luminance direction.
        let mut light_colors = TabBarColors::default();
        light_colors.inactive_tab = Some(config::TabBarColor {
            bg_color: config::RgbaColor::from((0xF2, 0xF2, 0xF5)),
            fg_color: config::RgbaColor::from((0x30, 0x30, 0x40)),
            ..Default::default()
        });
        light_colors.inactive_tab_hover = Some(config::TabBarColor {
            bg_color: config::RgbaColor::from((0xEB, 0xEB, 0xF0)),
            fg_color: config::RgbaColor::from((0x18, 0x18, 0x24)),
            ..Default::default()
        });
        let light_bar = config::RgbaColor::from((0xF2, 0xF2, 0xF5)).to_linear();
        let (l_bg, l_border, _) = popup_chrome_colors(light_bar, &light_colors);
        assert!(relative_luminance(l_bg) < relative_luminance(light_bar));
        assert!(contrast_ratio(l_border, light_bar) >= 2.75);
    }

    #[test]
    fn grid_popup_corners_cap_pill_radius_and_use_45_degree_slant_chamfers() {
        let pill = look(
            FancyTabBarStyle {
                tab_shape: TabShape::Pill,
                ..Default::default()
            },
            true,
        );
        let pc = pill.grid_popup_corners(27.).unwrap();
        let pr = pc.top_left.width.evaluate_as_pixels(WIDTH);
        assert!(pr <= 27. * 0.65 && pr >= 4., "pill grid radius={}", pr);
        let pci = pill.grid_popup_corners_inset(27., TAB_BORDER).unwrap();
        assert_eq!(
            pci.top_left.width.evaluate_as_pixels(WIDTH),
            pr - TAB_BORDER
        );

        let slant = look(
            FancyTabBarStyle {
                tab_shape: TabShape::Slant,
                tab_corner_size: Dimension::Cells(0.6),
                ..Default::default()
            },
            true,
        );
        let sc = slant.grid_popup_corners(27.).unwrap();
        assert_eq!(sc.top_left.width, sc.top_left.height);
        assert_eq!(sc.top_right.width, sc.top_left.width);
        assert_eq!(sc.top_right.height, Dimension::Pixels(0.));
        assert_eq!(sc.bottom_left.width, sc.top_left.width);
        assert_eq!(sc.bottom_left.height, Dimension::Pixels(0.));
        assert_eq!(sc.bottom_right.width, sc.bottom_right.height);
        let sci = slant.grid_popup_corners_inset(27., TAB_BORDER).unwrap();
        assert_eq!(sci.top_left.width, sci.top_left.height);
        assert_eq!(sci.top_right.width, sci.top_left.width);
        assert_eq!(sci.bottom_left.width, sci.top_left.width);
        assert!(
            sci.top_left.width.evaluate_as_pixels(WIDTH)
                <= sc.top_left.width.evaluate_as_pixels(WIDTH)
        );

        // Pill grid tiles shrink their corner radius concentrically when ringed.
        let tile = pill.grid_cell_corners(27.).unwrap();
        let tile_r = tile.top_left.width.evaluate_as_pixels(WIDTH);
        let tile_in = pill.grid_cell_corners_inset(27., 2.).unwrap();
        assert_eq!(
            tile_in.top_left.width.evaluate_as_pixels(WIDTH),
            tile_r - 2.
        );
        assert_eq!(slant.grid_cell_corners(27.), None);
    }

    #[test]
    fn truncate_line_to_cells_appends_ellipsis_without_splitting_wide_glyphs() {
        let attrs = CellAttributes::default();
        let ascii = Line::from_text("12: long-tab-title", &attrs, SEQ_ZERO, None);
        let cut = truncate_line_to_cells(&ascii, 8);
        assert_eq!(cut.as_str(), "12: lon\u{2026}");
        assert!(cut.len() <= 8);

        // Wide CJK glyphs (2 cells each): cutting at 4 cells keeps 1 wide glyph (2) + ellipsis (1) = 3 <= 4.
        let cjk = Line::from_text(
            "\u{6d4b}\u{8bd5}\u{6807}\u{9898}\u{5f88}\u{957f}",
            &attrs,
            SEQ_ZERO,
            None,
        );
        let cut_cjk = truncate_line_to_cells(&cjk, 4);
        assert_eq!(cut_cjk.as_str(), "\u{6d4b}\u{2026}");
        assert!(cut_cjk.len() <= 4);

        // Unchanged when already within budget.
        assert_eq!(truncate_line_to_cells(&ascii, 20).as_str(), ascii.as_str());
    }

    #[test]
    fn plan_local_expand_radius_scales_down_from_all_to_radius_zero() {
        // Small folder (3 tabs) expands all without a header cap when budget
        // allows. With these widths its stubs make Radius(0) wider than All, so
        // below All nothing fits and the group stays folded instead of drawing
        // a capsule wider than the room left for it.
        let small = [100.; 3];
        let small_all =
            local_expand_worst_width(&small, LocalExpandChoice::All, 70., 120., 100., 8., 4., 4.);
        assert_eq!(small_all, 8. + 3. * 100. + 2. * 4.);
        let small_r0 = local_expand_worst_width(
            &small,
            LocalExpandChoice::Radius(0),
            70.,
            120.,
            100.,
            8.,
            4.,
            4.,
        );
        assert!(small_r0 > small_all);
        assert_eq!(
            plan_local_expand_radius(&small, small_all, 70., 120., 100., 8., 4., 4.),
            Some(LocalExpandChoice::All)
        );
        assert_eq!(
            plan_local_expand_radius(&small, small_all - 1., 70., 120., 100., 8., 4., 4.),
            None
        );

        // Large folder (14 tabs) caps at Radius(2) even on a wide bar, then steps down to 1 and 0.
        let large = [100.; 14];
        let r2_w = local_expand_worst_width(
            &large,
            LocalExpandChoice::Radius(2),
            70.,
            120.,
            100.,
            8.,
            4.,
            4.,
        );
        let r1_w = local_expand_worst_width(
            &large,
            LocalExpandChoice::Radius(1),
            70.,
            120.,
            100.,
            8.,
            4.,
            4.,
        );
        assert!(r2_w > r1_w);
        assert_eq!(
            plan_local_expand_radius(&large, 5000., 70., 120., 100., 8., 4., 4.),
            Some(LocalExpandChoice::Radius(2))
        );
        assert_eq!(
            plan_local_expand_radius(&large, r2_w, 70., 120., 100., 8., 4., 4.),
            Some(LocalExpandChoice::Radius(2))
        );
        assert_eq!(
            plan_local_expand_radius(&large, r2_w - 1., 70., 120., 100., 8., 4., 4.),
            Some(LocalExpandChoice::Radius(1))
        );
        assert_eq!(
            plan_local_expand_radius(&large, r1_w - 1., 70., 120., 100., 8., 4., 4.),
            Some(LocalExpandChoice::Radius(0))
        );
        let r0_w = local_expand_worst_width(
            &large,
            LocalExpandChoice::Radius(0),
            70.,
            120.,
            100.,
            8.,
            4.,
            4.,
        );
        assert_eq!(
            plan_local_expand_radius(&large, r0_w, 70., 120., 100., 8., 4., 4.),
            Some(LocalExpandChoice::Radius(0))
        );
        assert_eq!(
            plan_local_expand_radius(&large, r0_w - 1., 70., 120., 100., 8., 4., 4.),
            None
        );
    }

    #[test]
    fn local_expand_worst_width_sums_each_window_and_edge_stubs() {
        // One trailing outlier tab must not be multiplied by the visible count,
        // and the right-edge window that contains it carries no right stub.
        let trailing = [80., 80., 80., 80., 80., 80., 340.];
        let r1_trailing = local_expand_worst_width(
            &trailing,
            LocalExpandChoice::Radius(1),
            70.,
            120.,
            100.,
            8.,
            4.,
            4.,
        );
        // Right-edge window [80, 80, 340]: chrome 8 + left stub 120 + stub_gap 4 + tabs 500 + 2*4.
        assert_eq!(r1_trailing, 640.);
        assert_eq!(
            plan_local_expand_radius(&trailing, 640., 70., 120., 100., 8., 4., 4.),
            Some(LocalExpandChoice::Radius(1))
        );
        let r2_trailing = local_expand_worst_width(
            &trailing,
            LocalExpandChoice::Radius(2),
            70.,
            120.,
            100.,
            8.,
            4.,
            4.,
        );
        // Right-edge window [80, 80, 80, 80, 340]: 8 + 124 + 660 + 4*4 = 808.
        assert_eq!(r2_trailing, 808.);
        assert_eq!(
            plan_local_expand_radius(&trailing, 808., 70., 120., 100., 8., 4., 4.),
            Some(LocalExpandChoice::Radius(2))
        );

        // Leading-edge outlier uses the header cap, never the wider left stub.
        let leading = [340., 80., 80., 80., 80., 80., 80.];
        let r1_leading = local_expand_worst_width(
            &leading,
            LocalExpandChoice::Radius(1),
            70.,
            120.,
            100.,
            8.,
            4.,
            4.,
        );
        // Start-edge window [340, 80, 80]: 8 + (70 + 4 + 4 + 100) + 500 + 8 = 694.
        assert_eq!(r1_leading, 694.);

        // Small group All sums real members once without stubs.
        let small = [80., 80., 340.];
        assert_eq!(
            local_expand_worst_width(&small, LocalExpandChoice::All, 70., 120., 100., 8., 4., 4.),
            8. + 500. + 8.
        );

        // Negative tab_gap and stub_gap (Slant look) combine per window.
        let slant = [100., 100., 200., 200., 200.];
        let r1_slant = local_expand_worst_width(
            &slant,
            LocalExpandChoice::Radius(1),
            70.,
            120.,
            100.,
            8.,
            -6.,
            -2.,
        );
        // start=1 [100,200,200]: 8 + (120 - 4 + 100) + 500 - 12 = 712.
        // start=2 [200,200,200]: 8 + (120 - 2) + 600 - 12 = 714.
        assert_eq!(r1_slant, 714.);
    }

    #[test]
    fn local_expand_worst_width_partitions_marks_by_hidden_side() {
        // Two marks sit on offsets 1 and 2, while trailing offsets 3..7 are
        // long. Each stub charges 40 px per mark inside its own hidden range,
        // so the same marks can never widen both stubs at the same offset.
        let members = [90., 210., 95., 275., 290., 310., 345.];
        let marks = [1usize, 2];
        let left_w = |rel: Range<usize>| -> anyhow::Result<f32> {
            let count = marks.iter().filter(|&&m| rel.contains(&m)).count() as f32;
            Ok(120. + 40. * count)
        };
        let right_w = |rel: Range<usize>| -> anyhow::Result<f32> {
            let count = marks.iter().filter(|&&m| rel.contains(&m)).count() as f32;
            Ok(90. + 40. * count)
        };
        let r1 = local_expand_worst_width_with_stubs(
            &members,
            LocalExpandChoice::Radius(1),
            70.,
            8.,
            -10.,
            -4.,
            left_w,
            right_w,
        )
        .unwrap();
        // start=3 [275,290,310]: left 0..3 has 2 marks (200), right 6..7 has 0 (90)
        //   -> 8 + (200 - 8 + 90) + 875 - 20 = 1145.
        // start=4 [290,310,345]: left 0..4 has 2 marks (200), no right stub
        //   -> 8 + (200 - 4) + 945 - 20 = 1129.
        assert_eq!(r1, 1145.);

        let r2 = local_expand_worst_width_with_stubs(
            &members,
            LocalExpandChoice::Radius(2),
            70.,
            8.,
            -10.,
            -4.,
            left_w,
            right_w,
        )
        .unwrap();
        // start=0 [90,210,95,275,290]: cap 70 + right 5..7 (90, 0 marks) -> 8 + 152 + 960 - 40 = 1080.
        // start=1 [210,95,275,290,310]: left 0..1 (120, 0 marks) + right 6..7 (90, 0 marks) -> 8 + 202 + 1180 - 40 = 1350.
        // start=2 [95,275,290,310,345]: left 0..2 (160, 1 mark) + no right stub -> 8 + 156 + 1315 - 40 = 1439.
        assert_eq!(r2, 1439.);
    }

    #[test]
    fn fill_rows_with_actual_capsule_width_is_monotonic_and_packs_tightly() {
        // Row 1 holds 1000 px, Row 2 starts with an expanded group whose worst
        // offset takes 700 px (fits in 3 rows) while its current offset draws
        // at 300 px. Packing with actual_w fills Row 2 without a phantom gap
        // and never exceeds the 3-row budget for any actual_w <= worst_w.
        let caps = [1000., 1000., 1000.];
        let mut worst_widths = vec![1000., 700., 200., 200., 200., 200., 200., 200.];
        let (worst_ranges, worst_fits) = fill_rows(&worst_widths, &caps, 3);
        assert!(worst_fits);
        assert_eq!(worst_ranges, vec![0..1, 1..3, 3..8]);

        for actual in [100., 300., 450., 599., 600., 700.] {
            worst_widths[1] = actual;
            let (ranges, fits) = fill_rows(&worst_widths, &caps, 3);
            assert!(fits, "actual_w={actual} must stay within 3 rows");
            if actual == 300. {
                assert_eq!(ranges, vec![0..1, 1..5, 5..8]);
            }
        }
    }

    #[test]
    fn expanded_capsule_fits_rejects_capsule_wider_than_its_row() {
        // Row 1 holds item 0 (900 px); item 1 starts Row 2 on its own. Even
        // though fill_rows places at least one item per row and fits item 2 on
        // Row 3, a 1200 px capsule exceeds Row 2's 1000 px capacity and must
        // be rejected so a narrower radius (or folded form) is chosen instead.
        let caps = [1000., 1000., 1000.];
        let folded = [900., 120., 400.];
        assert!(!expanded_capsule_fits(&folded, 1, 1200., &caps, 3));
        assert!(expanded_capsule_fits(&folded, 1, 1000., &caps, 3));
        assert!(expanded_capsule_fits(&folded, 1, 600., &caps, 3));
    }

    #[test]
    fn find_group_popup_anchor_unions_expanded_capsule_and_prefers_folded_group() {
        let mk = |x: usize, item_type: UIItemType| UIItem {
            x,
            y: 0,
            width: 50,
            height: 20,
            item_type,
        };
        let unrelated = mk(
            0,
            UIItemType::TabBar(TabBarItem::Tab {
                tab_idx: 1,
                active: false,
            }),
        );
        let left_stub = mk(
            10,
            UIItemType::TabBar(TabBarItem::TabGroupStub {
                group_idx: 2,
                scroll_to_end: Some(false),
            }),
        );
        let active_member = mk(
            100,
            UIItemType::TabBar(TabBarItem::Tab {
                tab_idx: 6,
                active: true,
            }),
        );
        let sibling_member = mk(
            150,
            UIItemType::TabBar(TabBarItem::Tab {
                tab_idx: 7,
                active: false,
            }),
        );
        let right_stub = mk(
            200,
            UIItemType::TabBar(TabBarItem::TabGroupStub {
                group_idx: 2,
                scroll_to_end: Some(true),
            }),
        );
        let expanded = vec![
            unrelated.clone(),
            left_stub,
            active_member.clone(),
            sibling_member.clone(),
            right_stub,
        ];

        // Spans from left stub (10) to right stub's right edge (250) -> center at 130.
        let anchor = find_group_popup_anchor(&expanded, 2, &(4..10)).unwrap();
        assert_eq!((anchor.x, anchor.width), (10, 240));

        // Fully expanded small group with no stubs unions its member tabs cleanly.
        let stubless = vec![unrelated, active_member, sibling_member];
        let stubless_anchor = find_group_popup_anchor(&stubless, 2, &(4..10)).unwrap();
        assert_eq!((stubless_anchor.x, stubless_anchor.width), (100, 100));

        // Folded group takes priority whenever present.
        let folded = mk(
            5,
            UIItemType::TabBar(TabBarItem::TabGroup {
                group_idx: 2,
                active: false,
            }),
        );
        let mut with_folded = expanded;
        with_folded.push(folded);
        let folded_anchor = find_group_popup_anchor(&with_folded, 2, &(4..10)).unwrap();
        assert_eq!((folded_anchor.x, folded_anchor.width), (5, 50));
    }

    #[test]
    fn pick_stub_tint_color_and_surface_colors_follow_marks_and_paint_mode() {
        use termwiz::color::SrgbaTuple;
        let palette = ColorPalette::default();
        let bar_rgb = SrgbaTuple::from_hsla(0., 0., 0.04, 1.);
        let inactive_rgb = SrgbaTuple::from_hsla(0., 0., 0.06, 1.);
        let teal = SrgbaTuple(0.05, 0.17, 0.22, 1.);
        let crimson = SrgbaTuple(0.16, 0.06, 0.10, 1.);
        let green = SrgbaTuple(0.07, 0.16, 0.12, 1.);
        let bright_green = SrgbaTuple(0.27, 0.87, 0.70, 1.);

        let mk_title = |bg: Option<SrgbaTuple>| {
            let mut attrs = CellAttributes::default();
            if let Some(rgb) = bg {
                attrs.set_background(ColorAttribute::TrueColorWithDefaultFallback(rgb));
            }
            Line::from_text("t", &attrs, SEQ_ZERO, None)
        };
        let titles = vec![
            mk_title(Some(bar_rgb)),
            mk_title(Some(teal)),
            mk_title(Some(crimson)),
            mk_title(Some(green)),
            mk_title(None),
        ];
        let bar_bg = bar_rgb.to_linear();
        let inactive_bg = inactive_rgb.to_linear();

        // Priority-ordered marks beat earlier-index tinted tabs.
        assert_eq!(
            pick_stub_tint_color(
                &titles,
                2,
                &(2..6),
                &[(4, "!"), (5, "\u{2713}")],
                &palette,
                bar_bg,
                inactive_bg,
            ),
            Some(crimson.to_linear())
        );
        // Without marks, falls back to the first tinted tab in range (skipping bar_bg).
        assert_eq!(
            pick_stub_tint_color(&titles, 2, &(2..6), &[], &palette, bar_bg, inactive_bg),
            Some(teal.to_linear())
        );
        // Untinted-only range returns None.
        assert_eq!(
            pick_stub_tint_color(&titles, 2, &(6..7), &[], &palette, bar_bg, inactive_bg),
            None
        );

        let colors = TabBarColors::default();
        let (popup_bg, _, popup_cell_bg) = popup_chrome_colors(bar_bg, &colors);
        let (neutral_bg, _, _, _) = stub_surface_colors(
            None,
            TitleBackgroundPaint::Fill,
            bar_bg,
            popup_bg,
            popup_cell_bg,
            &colors,
        );
        // Fill mode paints the stub background with the tint and keeps legible contrast.
        let (fill_bg, fill_fg, _, _) = stub_surface_colors(
            Some(green.to_linear()),
            TitleBackgroundPaint::Fill,
            bar_bg,
            popup_bg,
            popup_cell_bg,
            &colors,
        );
        assert_eq!(fill_bg, green.to_linear());
        assert!(contrast_ratio(fill_fg, fill_bg) >= 5.5);
        // Text mode keeps the neutral stub fill and tints the text.
        let (text_bg, text_fg, _, _) = stub_surface_colors(
            Some(bright_green.to_linear()),
            TitleBackgroundPaint::Text,
            bar_bg,
            popup_bg,
            popup_cell_bg,
            &colors,
        );
        assert_eq!(text_bg, neutral_bg);
        assert_eq!(text_fg, bright_green.to_linear());
    }
}
