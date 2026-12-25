//! A modifier-held preview owns a private pipe to one optional helper.
//! Dropping the sender (including on window teardown) closes the preview.
//! A visible preview stays until the modifier is released or the window
//! is used another way. At most one more match waits behind it.
//! Keep paths and surrounding terminal text out of process arguments and logs.
use super::{TermWindow, TermWindowNotif};
use crate::text_targets::{self, TextTarget};
use ::window::{Modifiers, MouseEventKind, PhysKeyCode, RawKeyEvent, Window, WindowOps};
use config::HoverPreview;
use mux::pane::{CachePolicy, Pane, PaneId};
use mux::Mux;
use smol::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use smol::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use termwiz::surface::SequenceNo;
use wezterm_term::StableRowIndex;

#[derive(Default)]
pub(super) struct HoverState {
    job: Option<Job>,
    // Another match the pointer rests on while `job` is still visible.
    // It takes over once its own preview is visible, or when `job` ends
    // first.
    next: Option<Job>,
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
    // The cells of the match as they were when the pointer found it.
    shown: String,
    mods: Modifiers,
    // Set while the helper's preview is visible: from its `ready` report
    // until it ends.
    ready: Arc<AtomicBool>,
    // The helper reports that the pointer is over its preview.
    inside: Arc<AtomicBool>,
    keep: smol::channel::Sender<()>,
}

impl Job {
    /// The helper has reported `ready` and has not ended.
    fn visible(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }
}

#[derive(Debug, PartialEq)]
enum Slot {
    Job,
    Next,
}

/// What a helper writes on a line of its own.
#[derive(Debug, PartialEq)]
enum Report {
    Ready,
    Inside,
    Outside,
}

#[derive(PartialEq)]
struct Target {
    pane: PaneId,
    hit: Arc<TextTarget>,
    cwd: Option<String>,
}

impl TermWindow {
    // Both renderers use the same precedence. A visible preview can replace
    // the highlight without changing the selected text or clipboard.
    pub(super) fn paint_selection(
        &self,
        pane: &dyn Pane,
    ) -> (
        Option<crate::selection::SelectionRange>,
        bool,
        Option<Arc<TextTarget>>,
    ) {
        let sel = self.selection(pane.pane_id());
        (
            sel.range,
            sel.rectangular,
            self.hover.highlight_on(pane).or_else(|| sel.target.clone()),
        )
    }

    fn hover_target(
        &mut self,
        config: &HoverPreview,
    ) -> Option<(Target, Arc<dyn Pane>, serde_json::Value)> {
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
        let for_drawer = self.is_for_command_drawer(event);
        let pos = self
            .panes_for_pointer(for_drawer)
            .into_iter()
            .rev()
            .find(|p| {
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
            pos.pane.clone(),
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
        let Some((target, pane, anchor)) = self.hover_target(config) else {
            self.hover.off_target();
            return;
        };
        let Some(slot) = self.hover.slot(&target) else {
            return;
        };
        let Some(window) = self.window.clone() else {
            return;
        };
        let shown = displayed(&*pane, &target.hit);
        let mut request =
            serde_json::json!({"text":target.hit.text, "cwd":target.cwd, "anchor":anchor})
                .to_string();
        request.push('\n');
        let ready = Arc::new(AtomicBool::new(false));
        let inside = Arc::new(AtomicBool::new(false));
        let (keep, rx) = smol::channel::bounded(1);
        let job = Some(Job {
            target,
            shown,
            mods,
            ready: ready.clone(),
            inside: inside.clone(),
            keep,
        });
        match slot {
            Slot::Job => self.hover.job = job,
            Slot::Next => self.hover.next = job,
        }
        let command = config.command.clone();
        let delay = Duration::from_millis(config.delay_ms);
        smol::spawn(async move {
            smol::Timer::after(delay).await;
            if rx.is_closed() {
                return;
            }
            if let Err(err) = run(&command, request, rx, &ready, &inside, &window).await {
                log::debug!("hover preview: {}", err.kind());
            }
            ready.store(false, Ordering::Release);
            settle_soon(&window);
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
        self.hover.settle();
        // A visible preview stays; `highlight_on` stops marking text the pane
        // no longer displays. A match still waiting for its preview goes with
        // the text under the pointer.
        let waiting = |job: &Option<Job>| {
            job.as_ref()
                .is_some_and(|job| job.target.pane == pane_id && !job.visible())
        };
        if !waiting(&self.hover.job) && !waiting(&self.hover.next) {
            return;
        }
        let live_config = self.config.clone();
        let Some(config) = &live_config.hover_preview else {
            return;
        };
        match self.hover_target(config) {
            Some((target, ..)) => {
                self.hover.slot(&target);
            }
            None => self.hover.off_target(),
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
        // Motion updates the preview. A button, the wheel or any other mouse
        // event dismisses it.
        self.hover.dismiss();
    }
}

impl HoverState {
    pub(super) fn cancel(&mut self) {
        self.screen = None;
        self.dismiss();
    }

    fn dismiss(&mut self) {
        self.job = None;
        self.next = None;
    }

    /// Treat the pointer as on no match: drop a match that is waiting for
    /// its preview and keep a visible preview.
    pub(super) fn off_target(&mut self) {
        if self.settle() {
            self.next = None;
        } else {
            self.job = None;
        }
    }

    /// Drop the previews that no longer fit the match under the pointer,
    /// then say where a helper for `target` belongs, or `None` when it
    /// needs none.
    fn slot(&mut self, target: &Target) -> Option<Slot> {
        if !self.settle() {
            self.job = self.job.take().filter(|job| job.target == *target);
            return self.job.is_none().then_some(Slot::Job);
        }
        let wanted = self
            .job
            .as_ref()
            .is_some_and(|job| job.target != *target && !job.inside.load(Ordering::Acquire));
        self.next = self
            .next
            .take()
            .filter(|next| wanted && next.target == *target);
        (wanted && self.next.is_none()).then_some(Slot::Next)
    }

    /// Let a match waiting behind a visible preview take over once its own
    /// preview is visible, or once the preview it waited behind is gone.
    /// Drop it instead while the pointer is inside the visible preview.
    /// Returns whether `job` is visible, read once, so a helper that ends
    /// meanwhile cannot split a decision.
    fn settle(&mut self) -> bool {
        let visible = self.job.as_ref().is_some_and(Job::visible);
        let Some(next) = &self.next else {
            return visible;
        };
        if !visible {
            self.job = self.next.take();
            return self.job.as_ref().is_some_and(Job::visible);
        }
        if self
            .job
            .as_ref()
            .is_some_and(|job| job.inside.load(Ordering::Acquire))
        {
            self.next = None;
        } else if next.visible() {
            self.job = self.next.take();
        }
        true
    }

    fn highlight(&self, pane: PaneId) -> Option<Arc<TextTarget>> {
        let job = self.job.as_ref()?;
        (job.target.pane == pane && job.visible()).then(|| job.target.hit.clone())
    }

    /// The match to mark in `pane`, while the pane still displays it.
    pub(super) fn highlight_on(&self, pane: &dyn Pane) -> Option<Arc<TextTarget>> {
        self.highlight(pane.pane_id()).filter(|hit| {
            self.job
                .as_ref()
                .is_some_and(|job| job.shown == displayed(pane, hit))
        })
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
        self.settle();
        self.next = None;
        let Some(job) = self.job.take() else {
            return false;
        };
        self.blocked = true;
        if key.modifiers.remove_positional_mods() != job.mods || !job.visible() {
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

/// The text in the cells of a match, to tell when a pane stops displaying it.
fn displayed(pane: &dyn Pane, target: &TextTarget) -> String {
    let mut text = String::new();
    for (row, columns) in &target.cells {
        let (_, lines) = pane.get_lines(*row..*row + 1);
        if let Some(line) = lines.first() {
            text.push_str(&line.columns_as_str(columns.clone()));
        }
        text.push('\n');
    }
    text
}

/// After a helper reports or ends, run `settle` on the GUI thread and
/// repaint.
fn settle_soon(window: &Window) {
    window.notify(TermWindowNotif::Apply(Box::new(|term_window| {
        term_window.hover.settle();
        if let Some(window) = &term_window.window {
            window.invalidate();
        }
    })));
}

/// The next report in a helper's output, or `None` at its end. Any other
/// line is skipped, sixteen bytes at a time, so a stray program cannot make
/// this hold more.
async fn next_report(output: &mut (impl AsyncBufRead + Unpin)) -> std::io::Result<Option<Report>> {
    let mut piece = Vec::new();
    let mut line_start = true;
    loop {
        piece.clear();
        if (&mut *output)
            .take(16)
            .read_until(b'\n', &mut piece)
            .await?
            == 0
        {
            return Ok(None);
        }
        if line_start {
            match piece.as_slice() {
                b"ready\n" => return Ok(Some(Report::Ready)),
                b"inside\n" => return Ok(Some(Report::Inside)),
                b"outside\n" => return Ok(Some(Report::Outside)),
                _ => {}
            }
        }
        line_start = piece.ends_with(b"\n");
    }
}

async fn run(
    command: &[String],
    request: String,
    keep: smol::channel::Receiver<()>,
    ready: &AtomicBool,
    inside: &AtomicBool,
    window: &Window,
) -> std::io::Result<()> {
    let mut child = Command::new(&command[0])
        .args(&command[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    // Release must close stdin even while the helper is still starting or
    // writing, so it is asked first.
    let pin = smol::future::or(
        async { Ok::<_, std::io::Error>(keep.recv().await.is_ok()) },
        async {
            input.write_all(request.as_bytes()).await?;
            let reports = async {
                while let Some(report) = next_report(&mut output).await? {
                    match report {
                        Report::Ready => ready.store(true, Ordering::Release),
                        Report::Inside => inside.store(true, Ordering::Release),
                        Report::Outside => inside.store(false, Ordering::Release),
                    }
                    settle_soon(window);
                }
                // Another process can still hold the helper's output open.
                // The helper's own exit ends the preview.
                std::future::pending::<std::io::Result<()>>().await
            };
            let exit = async { child.status().await.map(|_| ()) };
            smol::future::or(exit, reports).await?;
            Ok(false)
        },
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

    fn job_for(text: &str, visible: bool) -> (Job, smol::channel::Receiver<()>) {
        let (keep, rx) = smol::channel::bounded(1);
        let job = Job {
            target: Target {
                pane: 4,
                hit: Arc::new(TextTarget {
                    text: text.into(),
                    cells: vec![(0, 0..7)],
                }),
                cwd: None,
            },
            shown: text.into(),
            mods: Modifiers::ALT,
            ready: Arc::new(AtomicBool::new(visible)),
            inside: Arc::new(AtomicBool::new(false)),
            keep,
        };
        (job, rx)
    }

    fn job(visible: bool) -> (HoverState, smol::channel::Receiver<()>) {
        let (job, rx) = job_for("preview", visible);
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
            is_repeat: false,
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
    #[test]
    fn a_visible_preview_stays_when_the_pointer_leaves_its_match() {
        let (mut state, rx) = job(true);
        state.off_target();
        assert!(state.highlight(4).is_some() && !rx.is_closed());

        // Until its preview is visible, a match goes with the pointer.
        let (mut waiting, rx) = job(false);
        waiting.off_target();
        assert!(rx.is_closed());
    }

    #[test]
    fn another_match_takes_over_once_its_own_preview_is_visible() {
        let (mut state, first) = job(true);
        let (second, rx) = job_for("second", false);
        let target = second.target.hit.clone();
        assert_eq!(state.slot(&second.target), Some(Slot::Next));
        state.next = Some(second);
        // Resting on it starts no second helper, and the first preview stays.
        let same = Target {
            pane: 4,
            hit: target.clone(),
            cwd: None,
        };
        assert_eq!(state.slot(&same), None);
        assert!(!first.is_closed() && state.highlight(4).unwrap().text == "preview");

        state
            .next
            .as_ref()
            .unwrap()
            .ready
            .store(true, Ordering::Release);
        state.settle();
        assert!(first.is_closed() && !rx.is_closed());
        assert!(state.next.is_none() && state.highlight(4) == Some(target));
    }

    #[test]
    fn leaving_a_waiting_match_ends_only_its_helper() {
        let (mut state, first) = job(true);
        let (second, rx) = job_for("second", false);
        state.next = Some(second);
        state.off_target();
        assert!(rx.is_closed() && !first.is_closed());
        assert!(state.highlight(4).is_some());
    }

    #[test]
    fn a_pointer_inside_the_preview_starts_no_other() {
        let (mut state, first) = job(true);
        state
            .job
            .as_ref()
            .unwrap()
            .inside
            .store(true, Ordering::Release);
        let (second, rx) = job_for("second", true);
        assert_eq!(state.slot(&second.target), None);
        // A match that began waiting before the helper's report gives way too.
        state.next = Some(second);
        state.settle();
        assert!(rx.is_closed() && !first.is_closed());
        assert_eq!(state.highlight(4).unwrap().text, "preview");
    }

    #[test]
    fn return_keeps_the_visible_preview_and_ends_a_waiting_match() {
        let (mut state, first) = job(true);
        let (second, rx) = job_for("second", false);
        state.next = Some(second);
        assert!(state.handle_key(&key('\r')));
        assert_eq!(first.try_recv(), Ok(()));
        assert!(rx.is_closed() && state.next.is_none());
    }

    #[test]
    fn a_waiting_match_replaces_a_preview_that_ended_by_itself() {
        let (mut state, first) = job(true);
        let (second, rx) = job_for("second", false);
        state.next = Some(second);
        state
            .job
            .as_ref()
            .unwrap()
            .ready
            .store(false, Ordering::Release);
        state.settle();
        assert!(first.is_closed() && !rx.is_closed());
        assert_eq!(state.job.as_ref().unwrap().target.hit.text, "second");
    }

    fn reports(output: &[u8]) -> Vec<Report> {
        smol::block_on(async {
            let mut output = BufReader::new(output);
            let mut seen = vec![];
            while let Some(report) = next_report(&mut output).await.unwrap() {
                seen.push(report);
            }
            seen
        })
    }

    #[test]
    fn only_a_report_on_a_line_of_its_own_counts() {
        assert_eq!(
            reports(b"ready\ninside\noutside\n"),
            [Report::Ready, Report::Inside, Report::Outside]
        );
        // Sixteen bytes of something else, then a word that ends the line.
        assert_eq!(reports(b"0123456789abcdefready\n"), []);
        assert_eq!(
            reports(b"0123456789abcdef0123456789abcdefinside\nready\n"),
            [Report::Ready]
        );
        assert_eq!(reports(b"ready"), []);
        assert_eq!(reports(b" ready\nREADY\nready \n\n"), []);
    }

    #[test]
    fn other_output_is_skipped_whatever_its_bytes() {
        // A three-byte character split across two pieces, then bytes that
        // are no text at all.
        let mut output = "opening /tmp/a/\u{56fe}\n".as_bytes().to_vec();
        output.extend_from_slice(b"\xff\xfe\x00\nready\n");
        assert_eq!(reports(&output), [Report::Ready]);
    }
}
