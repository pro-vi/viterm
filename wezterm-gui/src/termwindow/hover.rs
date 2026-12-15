//! A modifier-held preview owns a private pipe to one optional helper.
//! Dropping the sender (including on window teardown) closes the preview.
//! Keep paths and surrounding terminal text out of process arguments and logs.
use super::TermWindow;
use crate::text_targets::{self, TextTarget};
use ::window::{Modifiers, MouseEventKind, PhysKeyCode, RawKeyEvent, Window, WindowOps};
use config::HoverPreview;
use mux::pane::{CachePolicy, PaneId};
use mux::Mux;
use smol::io::{AsyncReadExt, AsyncWriteExt};
use smol::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use termwiz::surface::SequenceNo;
use wezterm_term::StableRowIndex;

#[derive(Default)]
pub(super) struct HoverState {
    job: Option<Job>,
    screen: Option<ScreenTargets>,
    // Don't reopen on incidental mouse motion during an unrelated shortcut.
    blocked: bool,
    consumed: Option<u32>,
}

struct ScreenTargets {
    pane: PaneId,
    rows: std::ops::Range<StableRowIndex>,
    width: usize,
    seqno: SequenceNo,
    targets: Vec<Arc<TextTarget>>,
}

struct Job {
    target: Target,
    mods: Modifiers,
    ready: Arc<AtomicBool>,
    keep: smol::channel::Sender<()>,
}

#[derive(PartialEq)]
struct Target {
    pane: PaneId,
    hit: Arc<TextTarget>,
    cwd: Option<String>,
}

impl TermWindow {
    fn hover_target(&mut self, config: &HoverPreview) -> Option<(Target, serde_json::Value)> {
        let event = self.current_mouse_event.as_ref()?;
        if self.focused.is_none()
            || self.modal.borrow().is_some()
            || self.current_mouse_capture.is_some()
            || !event.mouse_buttons.is_empty()
            || self.resolve_ui_item(event).is_some()
        {
            return None;
        }
        let (px, py) = self.content_pixels(event);
        if px < 0 || py < 0 {
            return None;
        }
        let x = (px / self.render_metrics.cell_size.width) as usize;
        let y = (py / self.render_metrics.cell_size.height) as usize;
        let pos = self.get_panes_to_render().into_iter().find(|p| {
            (p.left..p.left + p.width).contains(&x) && (p.top..p.top + p.height).contains(&y)
        })?;
        let pane = &*pos.pane;
        let domain = Mux::get().get_domain(pane.domain_id())?;
        if !config.domains.iter().any(|d| d == domain.domain_name()) {
            return None;
        }
        let top = self
            .get_viewport(pane.pane_id())
            .unwrap_or_else(|| pane.get_dimensions().physical_top);
        let row = top + (y - pos.top) as StableRowIndex;
        let rows = top..top + pos.height as StableRowIndex;
        let seqno = pane.get_current_seqno();
        // A pointer can cross many cells of the same target. Resolve the
        // visible text once per viewport, and discard it on output or release.
        if !self.hover.screen.as_ref().is_some_and(|s| {
            s.pane == pane.pane_id() && s.width == pos.width && s.rows == rows && s.seqno == seqno
        }) {
            self.hover.screen = Some(ScreenTargets {
                pane: pane.pane_id(),
                width: pos.width,
                seqno,
                targets: text_targets::visible(pane, rows.clone(), pos.width, &config.rules),
                rows,
            });
        }
        let hit = text_targets::at(&self.hover.screen.as_ref()?.targets, x - pos.left, row)?;
        let range = hit.range();
        let cwd = match pane.get_current_working_dir(CachePolicy::AllowStale) {
            Some(url) => Some(
                url.to_file_path()
                    .ok()?
                    .into_os_string()
                    .into_string()
                    .ok()?,
            ),
            None => None,
        };

        // Keep the preview outside the text, including all rows of a wrapped
        // match. Text offsets are in the window's backing pixels, which may
        // have a different scale from the desktop's pointer coordinates.
        let cell = self.render_metrics.cell_size;
        let columns = if range.start.y == range.end.y {
            range.cols_for_row(row, false)
        } else {
            0..pos.width
        };
        let anchor = serde_json::json!({
            "x": event.screen_coords.x,
            "y": event.screen_coords.y,
            "left": (pos.left + columns.start) as isize * cell.width - px,
            "top": (range.start.y - row) * cell.height - py % cell.height,
            "width": columns.len() as isize * cell.width,
            "height": (range.end.y - range.start.y + 1) * cell.height,
        });
        Some((
            Target {
                pane: pane.pane_id(),
                hit,
                cwd,
            },
            anchor,
        ))
    }

    pub(super) fn update_hover(&mut self, mods: Modifiers) {
        let live_config = self.config.clone();
        let Some(config) = &live_config.hover_preview else {
            return;
        };
        let mods = mods.remove_positional_mods();
        if mods.is_empty() || mods != config.mods {
            self.hover.blocked = !mods.is_empty();
            self.hover.cancel();
            return;
        }
        if self.hover.blocked || config.command.is_empty() {
            return;
        }
        let Some((target, anchor)) = self.hover_target(config) else {
            self.hover.job = None;
            return;
        };
        if self.hover.job.as_ref().map(|job| &job.target) == Some(&target) {
            return;
        }
        let Some(window) = self.window.clone() else {
            return;
        };
        let mut request =
            serde_json::json!({"text":target.hit.text, "cwd":target.cwd, "anchor":anchor})
                .to_string();
        request.push('\n');
        let ready = Arc::new(AtomicBool::new(false));
        let (keep, rx) = smol::channel::bounded(1);
        self.hover.job = Some(Job {
            target,
            mods,
            ready: ready.clone(),
            keep,
        });
        let command = config.command.clone();
        let delay = Duration::from_millis(config.delay_ms);
        smol::spawn(async move {
            smol::Timer::after(delay).await;
            if rx.is_closed() {
                return;
            }
            if let Err(err) = run(&command, request, rx, &ready, &window).await {
                log::debug!("hover preview: {}", err.kind());
            }
            ready.store(false, Ordering::Release);
            window.invalidate();
        })
        .detach();
    }

    pub(super) fn check_hover_text(&mut self, pane_id: PaneId) {
        if self
            .hover
            .screen
            .as_ref()
            .is_some_and(|s| s.pane == pane_id)
        {
            self.hover.screen = None;
        }
        if !self
            .hover
            .job
            .as_ref()
            .is_some_and(|job| job.target.pane == pane_id)
        {
            return;
        }
        let live_config = self.config.clone();
        let Some(config) = &live_config.hover_preview else {
            return;
        };
        let current = self.hover_target(config);
        if current.as_ref().map(|(t, _)| t) != self.hover.job.as_ref().map(|job| &job.target) {
            self.hover.cancel();
        }
    }

    pub(super) fn hover_motion(&mut self) {
        if self.config.hover_preview.is_none() {
            return;
        }
        if let Some(event) = &self.current_mouse_event {
            if event.kind == MouseEventKind::Move {
                self.update_hover(event.modifiers);
                return;
            }
        }
        self.hover.job = None;
    }
}

impl HoverState {
    pub(super) fn cancel(&mut self) {
        self.screen = None;
        self.job = None;
    }

    pub(super) fn highlight(&self, pane: PaneId) -> Option<Arc<TextTarget>> {
        let job = self.job.as_ref()?;
        (job.target.pane == pane && job.ready.load(Ordering::Acquire))
            .then(|| job.target.hit.clone())
    }

    pub(super) fn handle_key(&mut self, key: &RawKeyEvent) -> bool {
        if self.consumed == Some(key.raw_code) {
            if !key.key_is_down {
                self.consumed = None;
            }
            return true;
        }
        if !key.key_is_down || key.key.is_modifier() {
            return false;
        }
        let Some(job) = self.job.take() else {
            return false;
        };
        self.blocked = true;
        if key.modifiers.remove_positional_mods() != job.mods || !job.ready.load(Ordering::Acquire)
        {
            return false;
        }
        match key.phys_code.or_else(|| key.key.to_phys()) {
            Some(PhysKeyCode::Return | PhysKeyCode::KeypadEnter) => {
                if job.keep.try_send(()).is_err() {
                    return false;
                }
            }
            Some(PhysKeyCode::Escape) => {}
            _ => return false,
        }
        self.consumed = Some(key.raw_code);
        true
    }
}

async fn run(
    command: &[String],
    request: String,
    keep: smol::channel::Receiver<()>,
    ready: &AtomicBool,
    window: &Window,
) -> std::io::Result<()> {
    let mut child = Command::new(&command[0])
        .args(&command[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut input = child.stdin.take().unwrap();
    let mut output = child.stdout.take().unwrap();
    // Release must close stdin even while the helper is still starting.
    let pin = smol::future::or(
        async {
            input.write_all(request.as_bytes()).await?;
            let mut reply = [0; 6];
            output.read_exact(&mut reply).await?;
            if &reply == b"ready\n" {
                ready.store(true, Ordering::Release);
                window.invalidate();
                child.status().await?;
            }
            Ok(false)
        },
        async { Ok::<_, std::io::Error>(keep.recv().await.is_ok()) },
    )
    .await?;
    if pin {
        input.write_all(b"keep\n").await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::selection::{SelectionCoordinate, SelectionRange};
    use mux::pane::LogicalLine;
    use termwiz::{cell::CellAttributes, hyperlink::Rule, surface::Line};

    use window::{Handled, KeyCode, KeyboardLedStatus};

    fn match_at(
        line: &LogicalLine,
        col: usize,
        row: StableRowIndex,
        rules: &[Rule],
    ) -> Option<(SelectionRange, String)> {
        text_targets::at(&text_targets::on_line(line, rules), col, row)
            .map(|t| (t.range(), t.text.clone()))
    }

    fn line(parts: &[&str]) -> LogicalLine {
        let make = |s: &str| Line::from_text(s, &CellAttributes::default(), 0, None);
        LogicalLine {
            logical: make(&parts.concat()),
            physical_lines: parts.iter().map(|s| make(s)).collect(),
            first_row: 18,
        }
    }

    #[test]
    fn match_uses_display_cells_across_soft_wraps() {
        let rules = [Rule::new(r"图/x\.png", "$0").unwrap()];
        let l = line(&["前 图/x", ".png tail"]);
        for (column, row) in [(3, 18), (4, 18), (6, 18), (0, 19), (3, 19)] {
            let (range, text) = match_at(&l, column, row, &rules).unwrap();
            assert_eq!(text, "图/x.png");
            assert_eq!(range.start, SelectionCoordinate::x_y(3, 18));
            assert_eq!(range.end, SelectionCoordinate::x_y(3, 19));
        }
        for (column, row) in [(0, 17), (2, 18), (7, 18), (4, 19), (0, 20)] {
            assert!(match_at(&l, column, row, &rules).is_none());
        }
    }

    #[test]
    fn match_selects_only_the_hovered_capture() {
        let rules = [Rule::with_highlight(r#"\[([^\]]+)\]"#, "$1", 1).unwrap()];
        let l = line(&["[first] [second]"]);
        // Match order is by length. Exercise the shorter match as well.
        assert_eq!(match_at(&l, 2, 18, &rules).unwrap().1, "first");
        assert!(match_at(&l, 8, 18, &rules).is_none());
        let (range, text) = match_at(&l, 10, 18, &rules).unwrap();
        assert_eq!(text, "second");
        assert_eq!(range.start, SelectionCoordinate::x_y(9, 18));
        assert_eq!(range.end, SelectionCoordinate::x_y(14, 18));
    }

    fn job(visible: bool) -> (HoverState, smol::channel::Receiver<()>) {
        let (keep, rx) = smol::channel::bounded(1);
        let job = Job {
            target: Target {
                pane: 4,
                hit: Arc::new(TextTarget {
                    text: "preview".into(),
                    cells: vec![(0, 0..7)],
                }),
                cwd: None,
            },
            mods: Modifiers::ALT,
            ready: Arc::new(AtomicBool::new(visible)),
            keep,
        };
        (
            HoverState {
                job: Some(job),
                ..Default::default()
            },
            rx,
        )
    }

    fn key(c: char) -> RawKeyEvent {
        RawKeyEvent {
            key: KeyCode::Char(c),
            modifiers: Modifiers::ALT | Modifiers::LEFT_ALT,
            leds: KeyboardLedStatus::empty(),
            phys_code: None,
            raw_code: c as u32,
            #[cfg(windows)]
            scan_code: 0,
            repeat_count: 1,
            key_is_down: true,
            handled: Handled::new(),
        }
    }

    #[test]
    fn only_ready_previews_claim_return_and_its_release() {
        let (mut loading, rx) = job(false);
        let mut enter = key('\r');
        assert_eq!(loading.highlight(4), None);
        assert!(!loading.handle_key(&enter));
        assert!(rx.is_closed() && rx.is_empty());

        let (mut state, rx) = job(true);
        assert!(state.highlight(4).is_some());
        assert!(state.highlight(5).is_none());
        assert!(state.handle_key(&enter));
        assert!(state.handle_key(&enter));
        enter.key_is_down = false;
        assert!(state.handle_key(&enter));
        assert_eq!(rx.try_recv(), Ok(()));
        assert!(rx.is_closed() && rx.is_empty());
        assert!(state.highlight(4).is_none());
        assert!(!state.handle_key(&key('\r')));
    }

    #[test]
    fn escape_dismisses_and_other_shortcuts_are_untouched() {
        for (e, handled) in [
            (key('\u{1b}'), true),
            (key('b'), false),
            (
                RawKeyEvent {
                    modifiers: Modifiers::NONE,
                    ..key('\r')
                },
                false,
            ),
        ] {
            let (mut state, rx) = job(true);
            assert_eq!(state.handle_key(&e), handled);
            assert!(rx.is_closed() && rx.is_empty());
        }
        let (mut state, rx) = job(true);
        state.cancel();
        assert!(!state.handle_key(&key('\r')));
        assert!(rx.is_closed() && rx.is_empty());
    }
}
