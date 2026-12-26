use crate::termwindow::command_drawer::is_raised;
use crate::termwindow::{RenderFrame, TermWindowNotif};
use ::window::bitmaps::atlas::OutOfTextureSpace;
use ::window::WindowOps;
use anyhow::Context;
use smol::Timer;
use std::time::{Duration, Instant};
use wezterm_font::ClearShapeCache;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllowImage {
    Yes,
    Scale(usize),
    No,
}

impl crate::TermWindow {
    pub fn paint_impl(&mut self, frame: &mut RenderFrame) {
        self.num_frames += 1;
        // If nothing on screen needs animating, then we can avoid
        // invalidating as frequently
        *self.has_animation.borrow_mut() = None;
        // Start with the assumption that we should allow images to render
        self.allow_images = AllowImage::Yes;

        let start = Instant::now();

        {
            let diff = start.duration_since(self.last_fps_check_time);
            if diff > Duration::from_secs(1) {
                let seconds = diff.as_secs_f32();
                self.fps = self.num_frames as f32 / seconds;
                self.num_frames = 0;
                self.last_fps_check_time = start;
            }
        }

        'pass: for pass in 0.. {
            match self.paint_pass() {
                Ok(_) => match self.render_state.as_mut().unwrap().allocated_more_quads() {
                    Ok(allocated) => {
                        if !allocated {
                            break 'pass;
                        }
                        self.invalidate_fancy_tab_bar();
                        self.invalidate_modal();
                    }
                    Err(err) => {
                        log::error!("{:#}", err);
                        break 'pass;
                    }
                },
                Err(err) => {
                    if let Some(&OutOfTextureSpace {
                        size: Some(size),
                        current_size,
                    }) = err.root_cause().downcast_ref::<OutOfTextureSpace>()
                    {
                        let result = if pass == 0 {
                            // Let's try clearing out the atlas and trying again
                            // self.clear_texture_atlas()
                            log::trace!("recreate_texture_atlas");
                            self.recreate_texture_atlas(Some(current_size))
                        } else {
                            log::trace!("grow texture atlas to {}", size);
                            self.recreate_texture_atlas(Some(size))
                        };
                        self.invalidate_fancy_tab_bar();
                        self.invalidate_modal();

                        if let Err(err) = result {
                            self.allow_images = match self.allow_images {
                                AllowImage::Yes => AllowImage::Scale(2),
                                AllowImage::Scale(2) => AllowImage::Scale(4),
                                AllowImage::Scale(4) => AllowImage::Scale(8),
                                AllowImage::Scale(8) => AllowImage::No,
                                AllowImage::No | _ => {
                                    log::error!(
                                        "Failed to {} texture: {}",
                                        if pass == 0 { "clear" } else { "resize" },
                                        err
                                    );
                                    break 'pass;
                                }
                            };

                            log::info!(
                                "Not enough texture space ({:#}); \
                                     will retry render with {:?}",
                                err,
                                self.allow_images,
                            );
                        }
                    } else if err.root_cause().downcast_ref::<ClearShapeCache>().is_some() {
                        self.invalidate_fancy_tab_bar();
                        self.invalidate_modal();
                        self.shape_generation += 1;
                        self.shape_cache.borrow_mut().clear();
                        self.line_to_ele_shape_cache.borrow_mut().clear();
                    } else {
                        log::error!("paint_pass failed: {:#}", err);
                        break 'pass;
                    }
                }
            }
        }
        log::debug!("paint_impl before call_draw elapsed={:?}", start.elapsed());

        self.call_draw(frame).ok();
        self.last_frame_duration = start.elapsed();
        log::debug!(
            "paint_impl elapsed={:?}, fps={}",
            self.last_frame_duration,
            self.fps
        );
        metrics::histogram!("gui.paint.impl").record(self.last_frame_duration);
        metrics::histogram!("gui.paint.impl.rate").record(1.);
        if let Some(waited) = self.key_to_paint.painted(Instant::now()) {
            metrics::histogram!("gui.key_to_paint").record(waited);
        }

        self.schedule_animation(Instant::now());
    }

    pub(crate) fn schedule_animation(&self, frame_started: Instant) {
        // Schedule continuous rendering for animated shaders
        if let Some(ref webgpu) = self.webgpu {
            if webgpu.has_postprocess() {
                let fps = self.config.webgpu_shader_fps;
                // A pane shader may be set to animate only for a while after
                // a change that starts its effects: the focused pane's cursor
                // or composed text, or a pane gaining focus.
                let animating = webgpu.pane_shader.borrow().is_none()
                    || self.shader_inputs.borrow().animating(
                        self.config
                            .webgpu_shader_animation_duration_ms
                            .map(Duration::from_millis),
                    );
                if fps > 0 && animating {
                    let frame_interval = Duration::from_millis(1000 / fps as u64);
                    self.update_next_frame_time(Some(frame_started + frame_interval));
                }
            }
        }

        // If self.has_animation is some, then the last render detected
        // image attachments with multiple frames, so we also need to
        // invalidate the viewport when the next frame is due
        if self.focused.is_some() {
            if let Some(next_due) = *self.has_animation.borrow() {
                let prior = *self.scheduled_animation.borrow();
                match prior {
                    Some(prior) if prior <= next_due => {
                        // Already due before that time
                    }
                    _ => {
                        self.scheduled_animation.borrow_mut().replace(next_due);
                        let window = self.window.clone().take().unwrap();
                        promise::spawn::spawn(async move {
                            Timer::at(next_due).await;
                            let win = window.clone();
                            window.notify(TermWindowNotif::Apply(Box::new(move |tw| {
                                if *tw.scheduled_animation.borrow() != Some(next_due) {
                                    return;
                                }
                                tw.scheduled_animation.borrow_mut().take();
                                if tw.tab_bar.next_progress_frame_due().is_some() {
                                    tw.update_title_post_status();
                                }
                                win.invalidate();
                            })));
                        })
                        .detach();
                    }
                }
            }
        }
    }

    pub fn paint_modal(&mut self) -> anyhow::Result<()> {
        if let Some(modal) = self.get_modal() {
            let elements = modal.computed_element(self)?;
            self.paint_panel_elements(&elements)?;
        }
        Ok(())
    }

    pub(crate) fn paint_panel_elements(
        &mut self,
        elements: &[crate::termwindow::box_model::ComputedElement],
    ) -> anyhow::Result<()> {
        let gl_state = self.render_state.as_ref().unwrap();
        let texture = gl_state.glyph_cache.borrow().atlas.texture();
        for computed in elements {
            if !computed.content.uses_atlas(&texture) {
                return Err(ClearShapeCache {}.into());
            }
            self.render_element(computed, gl_state, None)?;
            self.ui_items.extend(computed.ui_items());
        }
        Ok(())
    }

    pub fn paint_pass(&mut self) -> anyhow::Result<()> {
        let panes = self.get_panes_to_render();
        let splits = self.get_splits();
        let active = self.get_active_pane_or_overlay();
        self.paint_contents(panes, &splits, active, true)
    }

    pub(crate) fn paint_contents(
        &mut self,
        panes: Vec<mux::tab::PositionedPane>,
        splits: &[mux::tab::PositionedSplit],
        active: Option<std::sync::Arc<dyn mux::pane::Pane>>,
        live: bool,
    ) -> anyhow::Result<()> {
        {
            let gl_state = self.render_state.as_ref().unwrap();
            for layer in gl_state.layers.borrow().iter() {
                layer.clear_quad_allocation();
            }
        }

        // Clear out UI item positions; we'll rebuild these as we render
        self.ui_items.clear();
        self.shader_panes.borrow_mut().clear();

        let focused = self.focused.is_some();
        let window_is_transparent =
            !self.window_background.is_empty() || self.config.window_background_opacity != 1.0;

        let start = Instant::now();
        let gl_state = self.render_state.as_ref().unwrap();
        let layer = gl_state
            .layer_for_zindex(0)
            .context("layer_for_zindex(0)")?;
        let mut layers = layer.quad_allocator();
        log::trace!("quad map elapsed {:?}", start.elapsed());
        metrics::histogram!("quad.map").record(start.elapsed());

        let mut paint_terminal_background = false;

        // Render the full window background
        match (self.window_background.is_empty(), self.allow_images) {
            (false, AllowImage::Yes | AllowImage::Scale(_)) => {
                let bg_color = self.palette().background.to_linear();

                let top = panes
                    .iter()
                    .find(|p| p.is_active)
                    .map(|p| match self.get_viewport(p.pane.pane_id()) {
                        Some(top) => top,
                        None => p.pane.get_dimensions().physical_top,
                    })
                    .unwrap_or(0);

                let loaded_any = self
                    .render_backgrounds(bg_color, top)
                    .context("render_backgrounds")?;

                if !loaded_any {
                    // Either there was a problem loading the background(s)
                    // or they haven't finished loading yet.
                    // Use the regular terminal background until that changes.
                    paint_terminal_background = true;
                }
            }
            _ if window_is_transparent => {
                // Avoid doubling up the background color: the panes
                // will render out through the padding so there
                // should be no gaps that need filling in
            }
            _ => {
                paint_terminal_background = true;
            }
        }

        if paint_terminal_background {
            // Regular window background color
            let beneath = (0..panes.len()).filter(|idx| !is_raised(&panes, *idx));
            let background = if beneath.count() == 1 {
                // If we're the only pane, use the pane's palette
                // to draw the padding background
                panes[0].pane.palette().background
            } else {
                self.palette().background
            }
            .to_linear()
            .mul_alpha(self.config.window_background_opacity);

            self.filled_rectangle(
                &mut layers,
                0,
                euclid::rect(
                    0.,
                    0.,
                    self.dimensions.pixel_width as f32,
                    self.dimensions.pixel_height as f32,
                ),
                background,
            )
            .context("filled_rectangle for window background")?;
        }

        // A command overlay belongs to no tab, so it is not recorded as the
        // focused pane: the covered tab's pane keeps that, and gets no focus
        // events from being covered.
        let command_overlay_on_top = live && self.command_overlay_on_top().is_some();
        let strip_in_view =
            (0..panes.len()).any(|idx| is_raised(&panes, idx) && !panes[idx].is_active);
        for (idx, pos) in panes.iter().enumerate() {
            if live && pos.is_active {
                self.update_text_cursor(pos);
                if focused && !self.pane_unfocused_by_modal() {
                    let in_view = self.pane_in_view(&pos.pane);
                    in_view.advise_focus();
                    if !command_overlay_on_top {
                        mux::Mux::get().record_focus_for_current_identity(in_view.pane_id());
                    }
                }
            }
            if is_raised(&panes, idx) {
                // Text is drawn above every background of the same layer, so
                // a pane that covers another needs a layer of its own.
                let layer = self
                    .render_state
                    .as_ref()
                    .unwrap()
                    .layer_for_zindex(1)
                    .context("layer_for_zindex(1)")?;
                self.paint_pane(pos, &mut layer.quad_allocator(), true, strip_in_view)
            } else {
                self.paint_pane(pos, &mut layers, false, strip_in_view)
            }
            .context("paint_pane")?;
        }

        if let Some(pane) = active {
            for split in splits {
                self.paint_split(&mut layers, split, &pane)
                    .context("paint_split")?;
            }
        }

        if self.show_tab_bar {
            self.paint_tab_bar(&mut layers).context("paint_tab_bar")?;
        }

        self.paint_window_borders(&mut layers)
            .context("paint_window_borders")?;
        drop(layers);
        self.paint_modal().context("paint_modal")?;

        Ok(())
    }
}
