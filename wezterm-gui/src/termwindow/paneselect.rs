use crate::termwindow::box_model::*;
use crate::termwindow::modal::Modal;
use crate::termwindow::render::corners::{
    BOTTOM_LEFT_ROUNDED_CORNER, BOTTOM_RIGHT_ROUNDED_CORNER, TOP_LEFT_ROUNDED_CORNER,
    TOP_RIGHT_ROUNDED_CORNER,
};
use crate::termwindow::DimensionContext;
use crate::utilsprites::RenderMetrics;
use crate::TermWindow;
use config::keyassignment::{KeyAssignment, PaneSelectArguments, PaneSelectMode};
use config::Dimension;
use mux::Mux;
use std::cell::{Ref, RefCell};
use wezterm_term::{KeyCode, KeyModifiers, MouseEvent};

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) struct PaneLabels {
    targets: Vec<mux::pane::PaneId>,
    labels: Vec<String>,
    show_pane_ids: bool,
}

pub struct PaneSelector {
    element: RefCell<Option<Vec<ComputedElement>>>,
    labels: Vec<String>,
    targets: Vec<mux::pane::PaneId>,
    tab: std::sync::Weak<mux::tab::Tab>,
    selection: RefCell<String>,
    mode: PaneSelectMode,
    was_zoomed: bool,
    show_pane_ids: bool,
}

impl PaneSelector {
    pub fn new(term_window: &mut TermWindow, args: &PaneSelectArguments) -> Self {
        let alphabet = if args.alphabet.is_empty() {
            term_window.config.quick_select_alphabet.clone()
        } else {
            args.alphabet.clone()
        };

        // Ensure that we are un-zoomed and remember the original state
        let tab = Mux::get().get_active_tab_for_window(term_window.mux_window_id);
        let was_zoomed = tab.as_ref().is_some_and(|tab| tab.set_zoomed(false));
        let targets: Vec<_> = term_window
            .get_panes_in_tab_area()
            .iter()
            .map(|pos| pos.pane.pane_id())
            .collect();
        let labels =
            crate::overlay::quickselect::compute_labels_for_alphabet(&alphabet, targets.len());
        Self {
            element: RefCell::new(None),
            tab: tab
                .as_ref()
                .map(std::sync::Arc::downgrade)
                .unwrap_or_default(),
            targets,
            labels,
            selection: RefCell::new(String::new()),
            mode: args.mode,
            was_zoomed,
            show_pane_ids: args.show_pane_ids,
        }
    }

    pub(super) fn presentation(&self) -> PaneLabels {
        PaneLabels {
            targets: self.targets.clone(),
            labels: self.labels.clone(),
            show_pane_ids: self.show_pane_ids,
        }
    }

    pub(super) fn compute(
        term_window: &mut TermWindow,
        model: &PaneLabels,
        panes: &[mux::tab::PositionedPane],
    ) -> anyhow::Result<Vec<ComputedElement>> {
        let PaneLabels {
            targets,
            labels,
            show_pane_ids,
        } = model;
        let font = term_window.fonts.pane_select_font()?;
        let metrics = RenderMetrics::with_font_metrics(&font.metrics());

        let top_bar_height = if term_window.show_tab_bar && !term_window.config.tab_bar_at_bottom {
            term_window.tab_bar_pixel_height().unwrap()
        } else {
            0.
        };
        let (padding_left, padding_top) = term_window.padding_left_top();
        let border = term_window.get_os_border();
        let top_pixel_y = top_bar_height + padding_top + border.top.get() as f32;

        let mut elements = vec![];
        for pos in panes {
            let Some(label) = targets
                .iter()
                .position(|id| *id == pos.pane.pane_id())
                .and_then(|idx| labels.get(idx))
            else {
                continue;
            };
            let caption = if *show_pane_ids {
                format!("{}: {}", label, pos.pane.pane_id())
            } else {
                label.clone()
            };
            let element = Element::new(&font, ElementContent::Text(caption))
                .colors(ElementColors {
                    border: BorderColor::new(
                        term_window.config.pane_select_bg_color.to_linear().into(),
                    ),
                    bg: term_window.config.pane_select_bg_color.to_linear().into(),
                    text: term_window.config.pane_select_fg_color.to_linear().into(),
                })
                .padding(BoxDimension {
                    left: Dimension::Cells(0.25),
                    right: Dimension::Cells(0.25),
                    top: Dimension::Cells(0.),
                    bottom: Dimension::Cells(0.),
                })
                .border(BoxDimension::new(Dimension::Pixels(1.)))
                .border_corners(Some(Corners {
                    top_left: SizedPoly {
                        width: Dimension::Cells(0.25),
                        height: Dimension::Cells(0.25),
                        poly: TOP_LEFT_ROUNDED_CORNER,
                    },
                    top_right: SizedPoly {
                        width: Dimension::Cells(0.25),
                        height: Dimension::Cells(0.25),
                        poly: TOP_RIGHT_ROUNDED_CORNER,
                    },
                    bottom_left: SizedPoly {
                        width: Dimension::Cells(0.25),
                        height: Dimension::Cells(0.25),
                        poly: BOTTOM_LEFT_ROUNDED_CORNER,
                    },
                    bottom_right: SizedPoly {
                        width: Dimension::Cells(0.25),
                        height: Dimension::Cells(0.25),
                        poly: BOTTOM_RIGHT_ROUNDED_CORNER,
                    },
                }));

            let dimensions = term_window.dimensions;
            let pane_dims = pos.pane.get_dimensions();

            let computed = term_window.compute_element(
                &LayoutContext {
                    height: DimensionContext {
                        dpi: dimensions.dpi as f32,
                        pixel_max: dimensions.pixel_height as f32,
                        pixel_cell: metrics.cell_size.height as f32,
                    },
                    width: DimensionContext {
                        dpi: dimensions.dpi as f32,
                        pixel_max: dimensions.pixel_width as f32,
                        pixel_cell: metrics.cell_size.width as f32,
                    },
                    bounds: euclid::rect(
                        padding_left
                            + ((pos.left as f32 + pane_dims.cols as f32 / 2.)
                                * term_window.render_metrics.cell_size.width as f32),
                        top_pixel_y
                            + ((pos.top as f32 + pane_dims.viewport_rows as f32 / 2.)
                                * term_window.render_metrics.cell_size.height as f32),
                        pane_dims.cols as f32 * term_window.render_metrics.cell_size.width as f32,
                        pane_dims.viewport_rows as f32
                            * term_window.render_metrics.cell_size.height as f32,
                    ),
                    metrics: &metrics,
                    gl_state: term_window.render_state.as_ref().unwrap(),
                    zindex: 100,
                },
                &element,
            )?;
            elements.push(computed);
        }

        Ok(elements)
    }

    fn perform_selection(
        &self,
        pane_index: usize,
        term_window: &mut TermWindow,
    ) -> anyhow::Result<()> {
        let mux = Mux::get();
        let tab = match mux.get_active_tab_for_window(term_window.mux_window_id) {
            Some(tab) => tab,
            None => return Ok(()),
        };

        let tab_id = tab.tab_id();

        if term_window.tab_state(tab_id).overlay.is_none() {
            let panes = tab.iter_panes();
            let Some(pane_index) = self
                .targets
                .get(pane_index)
                .filter(|_| std::sync::Weak::ptr_eq(&self.tab, &std::sync::Arc::downgrade(&tab)))
                .and_then(|id| panes.iter().find(|pos| pos.pane.pane_id() == *id))
                .map(|p| p.index)
            else {
                self.selection.borrow_mut().clear();
                log::error!("The selected pane is no longer available");
                return Ok(());
            };

            match self.mode {
                PaneSelectMode::Activate => {
                    if panes.iter().position(|p| p.index == pane_index).is_some() {
                        tab.set_active_idx(pane_index);
                    }
                }
                PaneSelectMode::SwapWithActiveKeepFocus | PaneSelectMode::SwapWithActive => {
                    tab.swap_active_with_index(
                        pane_index,
                        self.mode == PaneSelectMode::SwapWithActiveKeepFocus,
                    );
                }
                PaneSelectMode::MoveToNewWindow => {
                    if let Some(pos) = panes.iter().find(|p| p.index == pane_index) {
                        let pane_id = pos.pane.pane_id();
                        promise::spawn::spawn(async move {
                            if let Err(err) = mux.move_pane_to_new_tab(pane_id, None, None).await {
                                log::error!("failed to move_pane_to_new_tab: {err:#}");
                            }
                        })
                        .detach();
                    }
                }
                PaneSelectMode::MoveToNewTab => {
                    if let Some(pos) = panes.iter().find(|p| p.index == pane_index) {
                        let pane_id = pos.pane.pane_id();
                        let window_id = term_window.mux_window_id;
                        promise::spawn::spawn(async move {
                            if let Err(err) = mux
                                .move_pane_to_new_tab(pane_id, Some(window_id), None)
                                .await
                            {
                                log::error!("failed to move_pane_to_new_tab: {err:#}");
                            }

                            mux.focus_pane_and_containing_tab(pane_id).ok();
                        })
                        .detach();
                    }
                }
            }
        }

        term_window.cancel_modal();
        Ok(())
    }
}

impl Drop for PaneSelector {
    fn drop(&mut self) {
        if self.was_zoomed {
            if let Some(tab) = self.tab.upgrade() {
                tab.set_zoomed(true);
            }
        }
    }
}

impl Modal for PaneSelector {
    fn perform_assignment(
        &self,
        _assignment: &KeyAssignment,
        _term_window: &mut TermWindow,
    ) -> bool {
        false
    }

    fn mouse_event(&self, _event: MouseEvent, _term_window: &mut TermWindow) -> anyhow::Result<()> {
        Ok(())
    }

    fn key_down(
        &self,
        key: KeyCode,
        mods: KeyModifiers,
        term_window: &mut TermWindow,
    ) -> anyhow::Result<bool> {
        match (key, mods) {
            (KeyCode::Escape, KeyModifiers::NONE) | (KeyCode::Char('g'), KeyModifiers::CTRL) => {
                term_window.cancel_modal();
            }
            (KeyCode::Char(c), KeyModifiers::NONE) | (KeyCode::Char(c), KeyModifiers::SHIFT) => {
                // Type to add to the selection
                let mut selection = self.selection.borrow_mut();
                selection.push(c);

                // and if we have a complete match, activate that pane
                if let Some(pane_index) = self.labels.iter().position(|s| s == &*selection) {
                    drop(selection);
                    self.perform_selection(pane_index, term_window)?;
                    return Ok(true);
                }
            }
            (KeyCode::Backspace, KeyModifiers::NONE) => {
                // Backspace to edit the selection
                let mut selection = self.selection.borrow_mut();
                selection.pop();
            }
            (KeyCode::Char('u'), KeyModifiers::CTRL) => {
                // CTRL-u to clear the selection
                let mut selection = self.selection.borrow_mut();
                selection.clear();
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn computed_element(
        &self,
        term_window: &mut TermWindow,
    ) -> anyhow::Result<Ref<'_, [ComputedElement]>> {
        if self.element.borrow().is_none() {
            let panes = term_window.get_panes_to_render();
            let element = Self::compute(term_window, &self.presentation(), &panes)?;
            self.element.borrow_mut().replace(element);
        }
        Ok(Ref::map(self.element.borrow(), |v| {
            v.as_ref().unwrap().as_slice()
        }))
    }

    fn reconfigure(&self, _term_window: &mut TermWindow) {
        self.element.borrow_mut().take();
    }
}
