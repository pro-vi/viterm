use crate::customglyph::*;
use crate::tabbar::{TabBarItem, TabEntry};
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
                TabBarItem::RightStatus | TabBarItem::LeftStatus | TabBarItem::None => element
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
                        ElementColors {
                            border: BorderColor {
                                left: bg,
                                right: edge,
                                top: bg,
                                bottom: bg,
                            },
                            bg: bg.into(),
                            text: fg_color
                                .unwrap_or_else(|| inactive_tab.fg_color.into())
                                .to_linear()
                                .into(),
                        }
                    })
                    .hover_colors({
                        let inactive_tab_hover = colors.inactive_tab_hover();
                        Some(ElementColors {
                            border: BorderColor::new(
                                bg_color
                                    .unwrap_or_else(|| inactive_tab_hover.bg_color.into())
                                    .to_linear(),
                            ),
                            bg: bg_color
                                .unwrap_or_else(|| inactive_tab_hover.bg_color.into())
                                .to_linear()
                                .into(),
                            text: fg_color
                                .unwrap_or_else(|| inactive_tab_hover.fg_color.into())
                                .to_linear()
                                .into(),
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
                    let (tab_idx, active, is_group) = match item.item {
                        TabBarItem::Tab { tab_idx, active } => (tab_idx, active, false),
                        // A group's tab index would only number a close
                        // button, which a group does not have.
                        TabBarItem::TabGroup { active, .. } => (0, active, true),
                        _ => unreachable!(),
                    };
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

        let mut children = vec![];

        if !left_status.is_empty() {
            children.push(
                Element::new(&font, ElementContent::Children(left_status))
                    .colors(bar_colors.clone()),
            );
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

        let border = self.get_os_border();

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
            let anchor = computed.ui_items().into_iter().find(|item| {
                matches!(item.item_type,
                    UIItemType::TabBar(TabBarItem::TabGroup { group_idx: g, .. }) if g == group_idx)
            })?;
            Some((group_idx, anchor))
        });
        let popup = match open_group {
            Some((group_idx, anchor)) => {
                let group = &self.tab_bar.folded()[group_idx];
                let active_tab = mux::Mux::get()
                    .get_window(self.mux_window_id)
                    .map(|window| window.get_active_tab_idx());
                let mut entries = vec![];
                for (tab_idx, active, entry) in group.entries(active_tab) {
                    let mut elem = item_to_elem(&entry);
                    if active {
                        elem = look.mark(elem, &font, marker_color);
                    }
                    elem.item_type = Some(UIItemType::TabGroupPopup(Some(tab_idx)));
                    entries.push(elem);
                }
                let edge = colors.inactive_tab_hover().bg_color.to_linear();
                let cell_height = metrics.cell_size.height as f32;
                let popup_pad_x = Dimension::Cells(0.4).evaluate_as_pixels(width_context);
                let popup_pad_y = Dimension::Cells(0.2).evaluate_as_pixels(height_context);
                let entry_margin_y = match look.style.tab_vertical_align {
                    TabVerticalAlign::TerminalEdge => {
                        Dimension::Cells(0.2).evaluate_as_pixels(height_context)
                    }
                    TabVerticalAlign::Middle => 0.,
                };
                let popup_height =
                    look.height + entry_margin_y + 2. * popup_pad_y + 2. * TAB_BORDER;
                let (outer_pad, inner_pad) =
                    look.outline_split(popup_height, popup_pad_x, popup_pad_y);
                let inner_popup = Element::new(&font, ElementContent::Children(entries))
                    .vertical_align(VerticalAlign::Top)
                    .padding(pixel_box(inner_pad))
                    .border(BoxDimension::new(Dimension::Pixels(0.)))
                    .border_corners(look.popup_corners_inset(popup_height, TAB_BORDER))
                    .colors(ElementColors {
                        border: BorderColor::new(bar_bg),
                        bg: bar_colors.bg.clone(),
                        text: bar_colors.text.clone(),
                    });
                let popup_box = Element::new(&font, ElementContent::Children(vec![inner_popup]))
                    .item_type(UIItemType::TabGroupPopup(None))
                    .vertical_align(VerticalAlign::Middle)
                    .padding(pixel_box(outer_pad))
                    .border(BoxDimension::new(Dimension::Pixels(0.)))
                    .border_corners(look.popup_corners(popup_height))
                    .colors(ElementColors {
                        border: BorderColor::new(edge),
                        bg: edge.into(),
                        text: bar_colors.text.clone(),
                    });
                let window_width = self.dimensions.pixel_width as f32;
                let popup_context = LayoutContext {
                    height: height_context,
                    width: width_context,
                    bounds: euclid::rect(
                        0.,
                        0.,
                        (window_width - 8.).max(1.),
                        self.dimensions.pixel_height as f32,
                    ),
                    metrics: &metrics,
                    gl_state: self.render_state.as_ref().unwrap(),
                    zindex: 100,
                };
                let mut boxed = self.compute_element(&popup_context, &popup_box)?;
                let item = euclid::rect(
                    anchor.x as f32,
                    anchor.y as f32,
                    anchor.width as f32,
                    anchor.height as f32,
                );
                let point_height = (cell_height * 0.5).round().max(4.);
                let point_width = (point_height * 1.6).round();
                let at_bottom = self.config.tab_bar_at_bottom;
                let origin = tabgrouppopup::popup_origin(
                    item,
                    boxed.bounds.size.to_untyped(),
                    window_width,
                    at_bottom,
                    point_height,
                    4.,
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
                    text: edge.into(),
                });
                let mut point = self.compute_element(&popup_context, &point)?;
                let point_x = tabgrouppopup::point_x(
                    item,
                    origin.x,
                    boxed.bounds.width(),
                    point_width,
                    look.corner_x.max(cell_height / 2.),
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
}
