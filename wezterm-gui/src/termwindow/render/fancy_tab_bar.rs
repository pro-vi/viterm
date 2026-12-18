use crate::customglyph::*;
use crate::tabbar::{format_stub_label, local_expand_window, StubDirection, TabBarItem, TabEntry};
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
        let inner = PixelDimension {
            left: (self.padding_x - outer.left).max(0.),
            right: (self.padding_x - outer.right).max(0.),
            top: (self.padding_y - outer.top).max(0.),
            bottom: (self.padding_y - outer.bottom).max(0.),
        };
        Some((outer, inner))
    }

    /// Puts the active tab inside an element of the marker color that
    /// shows around it on the marker's sides.
    fn mark(&self, mut tab: Element, font: &Rc<LoadedFont>, color: LinearRgba) -> Element {
        let Some((outer, inner)) = self.marker_split() else {
            return tab;
        };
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
/// for `choice` across every reachable active-tab offset in a group whose
/// members measure `member_widths`. Summing each reachable window's real member
/// widths and matching only the end stubs present at that offset keeps the
/// chosen radius invariant as the active tab steps within the folder without
/// letting one wide outlier tab over-budget every window.
#[allow(clippy::too_many_arguments)]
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
    let group_len = member_widths.len();
    if group_len == 0 {
        return chrome_w;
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
            (false, true) => cap_w + stub_gap + stub_gap + right_stub_w,
            (true, false) => left_stub_w + stub_gap,
            (true, true) => left_stub_w + stub_gap + stub_gap + right_stub_w,
        };
        worst = worst.max(chrome_w + ends_w + tabs_w);
    }
    worst
}

/// Picks the widest stable inline-expand radius that fits inside
/// `available_budget` across every active-tab offset in the group:
/// `All` (when `member_widths.len() <= LOCAL_EXPAND_ALL_MAX_TABS`) ->
/// `Radius(2)` -> `Radius(1)` -> `Radius(0)`, or `None` when not even
/// `Radius(0)` fits and the group has to stay folded.
#[allow(clippy::too_many_arguments)]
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

impl crate::TermWindow {
    pub fn invalidate_fancy_tab_bar(&mut self) {
        self.fancy_tab_bar.take();
    }

    /// The tab bar and the open tab group popup laid out against it, if one
    /// is open.
    pub fn build_fancy_tab_bar(
        &self,
        palette: &ColorPalette,
    ) -> anyhow::Result<(ComputedElement, Option<Vec<ComputedElement>>)> {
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

        let mut left_status = vec![];
        let mut left_eles = vec![];
        let mut right_eles = vec![];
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
                TabBarItem::Tab { active, .. } | TabBarItem::TabGroup { active, .. } => {
                    paint_title(
                        &item.title,
                        style.title_background_paints,
                        !active || style.active_tab_title_background,
                    )
                }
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
                TabBarItem::RightStatus
                | TabBarItem::LeftStatus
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
                | TabBarItem::TabGroup { active: true, .. } => {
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
                TabBarItem::Tab { .. } | TabBarItem::TabGroup { .. } => element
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
                TabBarItem::NewTabButton | TabBarItem::Tab { .. } | TabBarItem::TabGroup { .. } => {
                    1.
                }
                _ => 0.,
            })
            .sum();
        let max_tab_width = ((self.dimensions.pixel_width as f32 / num_tabs)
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
            left_status.push(
                Element::new(&font, ElementContent::Text("".to_string())).margin(BoxDimension {
                    left: Dimension::Cells(4.0), // FIXME: determine exact width of macos ... buttons
                    right: Dimension::Cells(0.),
                    top: Dimension::Cells(0.),
                    bottom: Dimension::Cells(0.),
                }),
            );
        }

        let stack_layers = stack_layer_colors(&colors, bar_bg);
        let active_tab_idx = mux::Mux::get()
            .get_window(self.mux_window_id)
            .map(|window| window.get_active_tab_idx());
        let mut active_expand_slot: Option<(usize, usize)> = None;

        for item in items {
            match item.item {
                TabBarItem::LeftStatus => left_status.push(item_to_elem(item)),
                TabBarItem::None | TabBarItem::RightStatus => right_eles.push(item_to_elem(item)),
                TabBarItem::WindowButton(_) => {
                    if self.config.integrated_title_button_alignment
                        == IntegratedTitleButtonAlignment::Left
                    {
                        left_eles.push(item_to_elem(item))
                    } else {
                        right_eles.push(item_to_elem(item))
                    }
                }
                TabBarItem::Tab { .. } | TabBarItem::TabGroup { .. } => {
                    let (tab_idx, active, group_idx) = match item.item {
                        TabBarItem::Tab { tab_idx, active } => (tab_idx, active, None),
                        // A group's tab index would only number a close
                        // button, which a group does not have.
                        TabBarItem::TabGroup { group_idx, active } => (0, active, Some(group_idx)),
                        _ => unreachable!(),
                    };
                    let is_group = group_idx.is_some();
                    if self.config.tab_group_expand_active && active {
                        if let Some(gidx) = group_idx {
                            active_expand_slot = Some((left_eles.len(), gidx));
                        }
                    }
                    let mut elem = item_to_elem(item);
                    elem.max_width = Some(Dimension::Pixels(max_tab_width));
                    elem.content = match elem.content {
                        ElementContent::Text(_) => unreachable!(),
                        ElementContent::Poly { .. } => unreachable!(),
                        ElementContent::Children(mut kids) => {
                            // A group closes no tab: its tabs are closed one by one.
                            if self.config.show_close_tab_button_in_tabs && !is_group {
                                kids.push(make_x_button(&font, &metrics, &colors, tab_idx, active));
                            }
                            ElementContent::Children(kids)
                        }
                    };
                    // Mark or outline the front card before adding trailing
                    // stack layers so the shell wraps only the front card
                    // instead of overwriting the stack's right padding.
                    if active {
                        elem = look.mark(elem, &font, marker_color);
                    } else if is_group {
                        let has_painted_bg = style.title_background_paints
                            == TitleBackgroundPaint::Fill
                            && item.title.get_cell(0).map_or(false, |c| {
                                c.attrs().background() != ColorAttribute::Default
                            });
                        if let InheritableColor::Color(bg) = elem.colors.bg {
                            if let Some(outline) =
                                inactive_group_outline(has_painted_bg, bg, bar_bg, &colors)
                            {
                                elem = look.outline(elem, &font, outline);
                            }
                        }
                    }
                    if is_group {
                        elem = look.stack(elem, &font, active, &stack_layers, bar_bg);
                    }
                    left_eles.push(elem);
                }
                _ => left_eles.push(item_to_elem(item)),
            }
        }

        let border = self.get_os_border();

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

        // Inline-expand the active folded group into a bounded neighbor capsule
        // sized to the row's remaining width without growing row height.
        if let Some((slot_idx, group_idx)) = active_expand_slot {
            if let Some(group) = self.tab_bar.folded().get(group_idx) {
                let measure_context = LayoutContext {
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
                };
                let (popup_bg, popup_border, popup_cell_bg) = popup_chrome_colors(bar_bg, &colors);
                let hover_fg = colors.inactive_tab_hover().fg_color.to_linear();
                let cell_width = metrics.cell_size.width as f32;
                let (outer_pad_x, inner_pad_x, capsule_height) =
                    look.local_expand_capsule_geometry();
                let capsule_chrome_w = 2. * (outer_pad_x + inner_pad_x);
                let stub_gap = look.stub_gap(cell_width);
                let show_index = self.config.show_tab_index_in_tab_bar;
                let zero_based = self.config.tab_and_split_indices_are_zero_based;

                let mut other_w = left_padding.evaluate_as_pixels(width_context);
                for el in &left_status {
                    other_w += self.compute_element(&measure_context, el)?.bounds.width();
                }
                for el in &right_eles {
                    other_w += self.compute_element(&measure_context, el)?.bounds.width();
                }
                for (idx, el) in left_eles.iter().enumerate() {
                    if idx != slot_idx {
                        other_w += self.compute_element(&measure_context, el)?.bounds.width();
                    }
                }
                let bar_content_w =
                    self.dimensions.pixel_width as f32 - (border.left + border.right).get() as f32;
                let group_margin_right =
                    look.group_margin().right.evaluate_as_pixels(width_context);
                let available_budget = (bar_content_w - other_w - group_margin_right).max(0.);

                let group_entries = group.entries(active_tab_idx);
                let make_member_elem =
                    |tab_idx: usize, active: bool, entry: &TabEntry, right_gap: f32| -> Element {
                        let mut elem = item_to_elem(entry);
                        elem.max_width = Some(Dimension::Pixels(max_tab_width));
                        elem.content = match elem.content {
                            ElementContent::Children(mut kids) => {
                                if self.config.show_close_tab_button_in_tabs {
                                    kids.push(make_x_button(
                                        &font, &metrics, &colors, tab_idx, active,
                                    ));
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
                    let w = self
                        .compute_element(&measure_context, &probe)?
                        .bounds
                        .width();
                    member_widths.push(w);
                }

                let cap_label = format_stub_label(
                    Some(&group.label),
                    &(0..0),
                    &[],
                    0,
                    StubDirection::Header,
                    show_index,
                    zero_based,
                );
                let cap_w = self
                    .compute_element(
                        &measure_context,
                        &make_local_expand_stub(
                            &font,
                            &look,
                            cap_label.clone(),
                            group_idx,
                            None,
                            0.,
                            None,
                            style.title_background_paints,
                            bar_bg,
                            popup_bg,
                            popup_cell_bg,
                            &colors,
                        ),
                    )?
                    .bounds
                    .width();
                let worst_left_range =
                    group.tabs.start..group.tabs.end.saturating_sub(1).max(group.tabs.start);
                let worst_left_label = format_stub_label(
                    Some(&group.label),
                    &worst_left_range,
                    &[],
                    2,
                    StubDirection::Left,
                    show_index,
                    zero_based,
                );
                let left_stub_w = self
                    .compute_element(
                        &measure_context,
                        &make_local_expand_stub(
                            &font,
                            &look,
                            worst_left_label,
                            group_idx,
                            Some(false),
                            0.,
                            None,
                            style.title_background_paints,
                            bar_bg,
                            popup_bg,
                            popup_cell_bg,
                            &colors,
                        ),
                    )?
                    .bounds
                    .width();
                let worst_right_range = (group.tabs.start + 1).min(group.tabs.end)..group.tabs.end;
                let worst_right_label = format_stub_label(
                    None,
                    &worst_right_range,
                    &[],
                    2,
                    StubDirection::Right,
                    show_index,
                    zero_based,
                );
                let right_stub_w = self
                    .compute_element(
                        &measure_context,
                        &make_local_expand_stub(
                            &font,
                            &look,
                            worst_right_label,
                            group_idx,
                            Some(true),
                            0.,
                            None,
                            style.title_background_paints,
                            bar_bg,
                            popup_bg,
                            popup_cell_bg,
                            &colors,
                        ),
                    )?
                    .bounds
                    .width();

                // Not even the active tab alone fits beside the other items:
                // the group stays folded rather than run past the edge.
                if let Some(choice) = plan_local_expand_radius(
                    &member_widths,
                    available_budget,
                    cap_w,
                    left_stub_w,
                    right_stub_w,
                    capsule_chrome_w,
                    look.tab_gap_px,
                    stub_gap,
                ) {
                    let active_offset = active_tab_idx
                        .and_then(|idx| idx.checked_sub(group.tabs.start))
                        .filter(|&off| off < group_entries.len())
                        .unwrap_or(0);
                    let window =
                        local_expand_window(group_entries.len(), active_offset, choice.radius());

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
                        let left_label = format_stub_label(
                            Some(&group.label),
                            &left_range,
                            &[],
                            2,
                            StubDirection::Left,
                            show_index,
                            zero_based,
                        );
                        let left_tint = pick_stub_tint_color(
                            &group.titles,
                            group.tabs.start,
                            &left_range,
                            &[],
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
                        capsule_children
                            .push(make_member_elem(*tab_idx, *active, entry, right_gap));
                    }

                    if has_right_stub {
                        let right_range = (group.tabs.start + window.end)..group.tabs.end;
                        let right_label = format_stub_label(
                            None,
                            &right_range,
                            &[],
                            2,
                            StubDirection::Right,
                            show_index,
                            zero_based,
                        );
                        let right_tint = pick_stub_tint_color(
                            &group.titles,
                            group.tabs.start,
                            &right_range,
                            &[],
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

                    let inner_capsule =
                        Element::new(&font, ElementContent::Children(capsule_children))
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
                    let outer_capsule =
                        Element::new(&font, ElementContent::Children(vec![inner_capsule]))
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
                    left_eles[slot_idx] = outer_capsule;
                }
            }
        }

        let mut children = vec![];

        if !left_status.is_empty() {
            children.push(
                Element::new(&font, ElementContent::Children(left_status))
                    .colors(bar_colors.clone()),
            );
        }

        children.push(
            Element::new(&font, ElementContent::Children(left_eles))
                .vertical_align(look.vertical_align())
                .colors(bar_colors.clone())
                .padding(BoxDimension {
                    left: left_padding,
                    right: Dimension::Cells(0.),
                    top: Dimension::Cells(0.),
                    bottom: Dimension::Cells(0.),
                })
                .zindex(1),
        );
        children.push(
            Element::new(&font, ElementContent::Children(right_eles))
                .colors(bar_colors.clone())
                .float(Float::Right),
        );

        let content = ElementContent::Children(children);

        let tabs = Element::new(&font, content)
            .display(DisplayType::Block)
            .item_type(UIItemType::TabBar(TabBarItem::None))
            .min_width(Some(Dimension::Pixels(self.dimensions.pixel_width as f32)))
            .min_height(Some(Dimension::Pixels(tab_bar_height)))
            .vertical_align(look.vertical_align())
            .colors(bar_colors.clone());

        let mut computed = self.compute_element(
            &LayoutContext {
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
            },
            &tabs,
        )?;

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

                let group_entries = group.entries(active_tab);
                let safe_inline_gap = if look.tab_gap_px < 0. {
                    Dimension::Pixels((cell_width * 0.35).round().max(4.))
                } else {
                    look.style.tab_gap
                };
                let mut inline_entries = Vec::with_capacity(group_entries.len());
                let mut total_inline_width = 0.0f32;
                let mut max_inline_item_width = 0.0f32;
                let entry_count = group_entries.len();
                for (k, (tab_idx, active, entry)) in group_entries.iter().enumerate() {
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
                    }
                    elem.margin.right = if k + 1 < entry_count {
                        safe_inline_gap
                    } else {
                        Dimension::Pixels(0.)
                    };
                    elem.item_type = Some(UIItemType::TabGroupPopup(Some(*tab_idx)));
                    let measured_w = self.compute_element(&popup_context, &elem)?.bounds.width();
                    total_inline_width += measured_w;
                    max_inline_item_width = max_inline_item_width.max(measured_w);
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
                    let grid_row_h = cell_height + 2. * cell_pad_y;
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
                    let title_budget = (cell_content_w - 2.).max(1.);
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

                            let (cell_bg, cell_fg, cell_hover) = if *active {
                                let bg = bg_color
                                    .unwrap_or_else(|| active_tab_colors.bg_color.to_linear());
                                let fg = fg_color
                                    .unwrap_or_else(|| active_tab_colors.fg_color.to_linear());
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

                            // Flatten Element::with_line's text runs directly into
                            // the cell so each run inherits cell_elem's text and
                            // hover_colors (box_model inherits only one level).
                            let mut cell_children =
                                match Element::with_line(&font, &fitted_line, palette).content {
                                    ElementContent::Children(runs) => runs
                                        .into_iter()
                                        .map(|run| run.vertical_align(VerticalAlign::Middle))
                                        .collect(),
                                    _ => vec![],
                                };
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

        Ok((computed, popup))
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
