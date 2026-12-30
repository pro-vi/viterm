use crate::domain::ClientInner;
use crate::pane::clientpane::ClientPane;
use anyhow::anyhow;
use codec::*;
use config::configuration;
use lru::LruCache;
use mux::pane::PaneId;
use mux::renderable::{RenderableDimensions, StableCursorPosition};
use mux::Mux;
use promise::BrokenPromise;
use rangeset::*;
use ratelim::RateLimiter;
use std::cell::RefCell;
use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::ops::{Deref, Range};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use termwiz::cell::{Cell, CellAttributes, Underline};
use termwiz::color::AnsiColor;
use termwiz::image::{ImageCell, ImageData};
use termwiz::surface::{SequenceNo, SEQ_ZERO};
use url::Url;
use wezterm_term::{KeyCode, KeyModifiers, Line, StableRowIndex};

const MAX_POLL_INTERVAL: Duration = Duration::from_secs(30);
const BASE_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// A line in the clustered form that the terminal uses for scrollback.
/// Lines received from the server hold a `Cell` for each column, and each
/// cell with true color attributes has its own heap allocation. The cache
/// can hold `scrollback_lines` lines for each pane, so it only holds lines
/// in this form, which is several times smaller for most text.
#[derive(Debug)]
struct CompressedLine(Line);

impl CompressedLine {
    fn edit(&mut self, change: impl FnOnce(&mut Line)) {
        // A predicted combining character joins the cell before it when the
        // line is compressed, but the length still counts it as a cell.
        // Expand the line first, so that `change` can rely on the length.
        self.0.cells_mut();
        change(&mut self.0);
        self.0.compress_for_scrollback();
    }
}

impl From<Line> for CompressedLine {
    fn from(mut line: Line) -> Self {
        line.compress_for_scrollback();
        Self(line)
    }
}

impl Deref for CompressedLine {
    type Target = Line;

    fn deref(&self) -> &Line {
        &self.0
    }
}

#[derive(Debug)]
enum LineEntry {
    // Up to date wrt. server and has been rendered at least once
    Line(CompressedLine),
    // Currently being downloaded from the server
    Fetching(Instant),
    // We have a version of the line locally and are treating it
    // as needing rendering because we are also in the process of
    // downloading a newer version from the server
    LineAndFetching(CompressedLine, Instant),
    // We have a local copy but it is stale and will need to be
    // fetched again
    Stale(CompressedLine),
    // The text is current. The server cannot identify all overlapping
    // images in this revision. Retrying the same request cannot help.
    TextOnly(CompressedLine),
}

fn current_rows(
    cache: &LruCache<StableRowIndex, LineEntry>,
    range: Range<StableRowIndex>,
    seqno: SequenceNo,
    images: mux::pane::ImageRequirement,
) -> bool {
    // changed_since treats sequence zero as requiring a repaint, including a
    // real empty line. The cache entry distinguishes it from a placeholder.
    !range.is_empty()
        && range.into_iter().all(|row| {
            let line = match cache.peek(&row) {
                Some(LineEntry::Line(line)) => line,
                Some(LineEntry::TextOnly(line))
                    if images == mux::pane::ImageRequirement::Available =>
                {
                    line
                }
                _ => return false,
            };
            line.current_seqno() <= seqno
        })
}

impl LineEntry {
    fn kind(&self) -> (&'static str, Option<Instant>) {
        match self {
            Self::Line(_) => ("Line", None),
            Self::Fetching(since) => ("Fetching", Some(*since)),
            Self::LineAndFetching(_, since) => ("LineAndFetching", Some(*since)),
            Self::Stale(_) => ("Stale", None),
            Self::TextOnly(_) => ("TextOnly", None),
        }
    }
}

pub struct RenderableInner {
    pub client: Arc<ClientInner>,
    remote_pane_id: PaneId,
    local_pane_id: PaneId,
    last_poll: Instant,
    pub dead: bool,
    poll_in_progress: AtomicBool,
    poll_interval: Duration,

    cursor_position: StableCursorPosition,
    pub dimensions: RenderableDimensions,

    lines: LruCache<StableRowIndex, LineEntry>,
    pub title: String,
    pub working_dir: Option<Url>,
    pub seqno: SequenceNo,

    fetch_limiter: RateLimiter,

    last_send_time: Instant,
    pub last_recv_time: Instant,
    last_late_dirty: Instant,
    last_input_rtt: u64,

    pub input_serial: InputSerial,
    layout_generation: u64,
    /// The rows that have arrived since the last change of layout. A row stays
    /// here while it is fetched again, until its text comes without its images:
    /// a pane that repaints faster than the server answers always waits for
    /// some row, and would never be ready.
    hydrated_rows: RangeSet<StableRowIndex>,
}

pub struct RenderableState {
    pub inner: RefCell<RenderableInner>,
}

// A full viewport must fit even when the user keeps no scrollback.
// Otherwise a scan can evict its first row before reaching its last.
fn line_capacity(scrollback: usize, viewport: usize) -> NonZeroUsize {
    NonZeroUsize::new(scrollback.max(128).max(viewport)).unwrap()
}

impl RenderableInner {
    pub fn new(
        client: &Arc<ClientInner>,
        remote_pane_id: PaneId,
        local_pane_id: PaneId,
        dimensions: RenderableDimensions,
        title: &str,
        fetch_limiter: RateLimiter,
    ) -> Self {
        let now = Instant::now();

        Self {
            client: Arc::clone(client),
            remote_pane_id,
            local_pane_id,
            last_poll: now,
            dead: false,
            poll_in_progress: AtomicBool::new(false),
            poll_interval: BASE_POLL_INTERVAL,
            cursor_position: StableCursorPosition::default(),
            dimensions,
            lines: LruCache::new(line_capacity(
                configuration().scrollback_lines,
                dimensions.viewport_rows,
            )),
            title: title.to_string(),
            working_dir: None,
            fetch_limiter,
            last_send_time: now,
            last_recv_time: now,
            last_late_dirty: now,
            last_input_rtt: 0,
            input_serial: InputSerial::empty(),
            seqno: SEQ_ZERO,
            layout_generation: 0,
            hydrated_rows: RangeSet::new(),
        }
    }

    pub fn layout_generation(&self) -> u64 {
        self.layout_generation
    }

    pub fn viewport_ready(&self) -> bool {
        if self.dead {
            return true;
        }
        let rows = self.dimensions.viewport_rows;
        if rows == 0 {
            return false;
        }
        let top = self.dimensions.physical_top;
        let end = top + rows as StableRowIndex;
        (top..end).all(|r| self.hydrated_rows.contains(r))
    }

    /// Returns true if we think we should display the laggy connection
    /// indicator.  If we're past our poll interval and more recently
    /// tried to send something than receive something, the UI is worth
    /// showing.
    pub fn is_tardy(&self) -> bool {
        let elapsed = self.last_recv_time.elapsed();
        if elapsed > self.poll_interval.max(Duration::from_secs(3)) {
            self.last_send_time > self.last_recv_time
        } else {
            false
        }
    }

    /// Predictive echo can be noisy when the link is working well,
    /// so we only employ it when it looks like the latency is high.
    fn should_predict(&self) -> bool {
        self.client
            .local_echo_threshold_ms
            .map(|thresh| self.last_input_rtt >= thresh)
            .unwrap_or(false)
    }

    /// Compute a "prediction" and apply it to the line data that we
    /// have available, marking it as dirty so that it gets rendered.
    /// The prediction is basically just local echo.
    /// Open questions:
    /// how do we tell if the intent is to suppress local echo during eg:
    ///  * password prompt?  One option is to look back and see if the line
    ///                      looks like a password prompt.
    ///  * normal mode in vim: letter presses are typically movement or
    ///                        other editor commands
    /// There are bound to be a number of other edge cases that we should
    /// handle.
    fn apply_prediction(&mut self, c: KeyCode, line: &mut Line) {
        let text = line.as_str();
        if text.contains("sword") {
            // This line might be a password prompt.  Don't force
            // on local echo here, as we don't want to reveal content
            // from their password
            return;
        }

        match c {
            KeyCode::Enter => {
                self.cursor_position.x = 0;
                self.cursor_position.y += 1;
            }
            KeyCode::UpArrow => {
                self.cursor_position.y = self.cursor_position.y.saturating_sub(1);
            }
            KeyCode::DownArrow => {
                self.cursor_position.y += 1;
            }
            KeyCode::RightArrow => {
                self.cursor_position.x += 1;
            }
            KeyCode::LeftArrow => {
                self.cursor_position.x = self.cursor_position.x.saturating_sub(1);
            }
            KeyCode::Delete => {
                line.erase_cell(self.cursor_position.x, SEQ_ZERO);
            }
            KeyCode::Backspace => {
                if self.cursor_position.x > 0 {
                    line.erase_cell(self.cursor_position.x - 1, SEQ_ZERO);
                    self.cursor_position.x -= 1;
                }
            }
            KeyCode::Char(c) => {
                let cell = Cell::new(
                    c,
                    CellAttributes::default()
                        .set_underline(Underline::Double)
                        .clone(),
                );

                let width = cell.width();
                line.set_cell(self.cursor_position.x, cell, SEQ_ZERO);
                // Adjust the cursor to reflect the width of this new cell
                self.cursor_position.x += width;
            }
            _ => {}
        }
    }

    /// Based on a keypress, apply a "prediction" of what the terminal
    /// content will look like once we receive the response from the
    /// remote system.  The prediction helps to reduce perceived latency
    /// when a user is typing at any reasonable velocity.
    pub fn predict_from_key_event(&mut self, key: KeyCode, mods: KeyModifiers) {
        if !self.should_predict() {
            return;
        }

        let c = match key {
            KeyCode::LeftArrow
            | KeyCode::RightArrow
            | KeyCode::UpArrow
            | KeyCode::DownArrow
            | KeyCode::Delete
            | KeyCode::Backspace
            | KeyCode::Enter
            | KeyCode::Char(_) => key,
            _ => return,
        };
        if mods != KeyModifiers::NONE && mods != KeyModifiers::SHIFT {
            return;
        }

        let row = self.cursor_position.y;
        match self.lines.pop(&row) {
            Some(LineEntry::Stale(mut line)) | Some(LineEntry::Line(mut line)) => {
                line.edit(|line| self.apply_prediction(c, line));
                self.lines.put(row, LineEntry::Line(line));
            }
            Some(LineEntry::LineAndFetching(mut line, instant)) => {
                line.edit(|line| self.apply_prediction(c, line));
                self.lines
                    .put(row, LineEntry::LineAndFetching(line, instant));
            }
            Some(entry) => {
                self.lines.put(row, entry);
            }
            None => {}
        }
    }

    fn apply_paste_prediction(&mut self, row: usize, text: &str, line: &mut Line) {
        let attrs = CellAttributes::default()
            .set_underline(Underline::Double)
            .clone();

        let text_line = Line::from_text(text, &attrs, SEQ_ZERO, None);

        if row == 0 {
            for cell in text_line.visible_cells() {
                line.set_cell(self.cursor_position.x, cell.as_cell(), SEQ_ZERO);
                self.cursor_position.x += cell.width();
            }
        } else {
            // The pasted line replaces the data for the existing line
            line.resize_and_clear(0, SEQ_ZERO, CellAttributes::default());
            line.append_line(text_line, SEQ_ZERO);
            self.cursor_position.x = line.len();
        }
    }

    pub fn predict_from_paste(&mut self, text: &str) {
        if !self.should_predict() {
            return;
        }

        let text = textwrap::fill(text, self.dimensions.cols);
        let lines: Vec<&str> = text.split("\n").collect();

        for (idx, paste_line) in lines.iter().enumerate() {
            let row = self.cursor_position.y + idx as StableRowIndex;

            match self.lines.pop(&row) {
                Some(LineEntry::Stale(mut line)) | Some(LineEntry::Line(mut line)) => {
                    line.edit(|line| self.apply_paste_prediction(idx, paste_line, line));
                    self.lines.put(row, LineEntry::Line(line));
                }
                Some(LineEntry::LineAndFetching(mut line, instant)) => {
                    line.edit(|line| self.apply_paste_prediction(idx, paste_line, line));
                    self.lines
                        .put(row, LineEntry::LineAndFetching(line, instant));
                }
                Some(entry) => {
                    self.lines.put(row, entry);
                }
                None => {}
            }
        }
        self.cursor_position.y += lines.len().saturating_sub(1) as StableRowIndex;
    }

    pub fn update_last_send(&mut self) {
        self.last_send_time = Instant::now();
        self.poll_interval = BASE_POLL_INTERVAL;
    }

    pub fn apply_changes_to_surface(
        &mut self,
        delta: GetPaneRenderChangesResponse,
        bonus_lines: Vec<(StableRowIndex, Line)>,
    ) {
        log::trace!(
            "apply_changes_to_surface local={} remote={}",
            self.local_pane_id,
            self.remote_pane_id
        );
        let now = Instant::now();
        self.poll_interval = BASE_POLL_INTERVAL;
        self.last_recv_time = now;

        let mut dirty = RangeSet::new();
        for r in delta.dirty_lines {
            dirty.add_range(r.clone());
        }
        if delta.cursor_position != self.cursor_position {
            dirty.add(self.cursor_position.y);
            // But note that the server may have sent this in bonus_lines;
            // we'll address that below
            dirty.add(delta.cursor_position.y);
        }

        // Keep track of the approximate round trip time by recording how
        // long it took for this response to come back
        if let Some(serial) = delta.input_serial {
            self.last_input_rtt = serial.elapsed_millis();
        }

        // When it comes to updating the cursor position, if the update was tagged
        // with keyboard input, we'll only take the position if the update comes from
        // the most recent key event.  This helps to prevent the cursor wiggling if the
        // user is typing more than one character per roundtrip interval--the wiggle
        // manifests because we may have already predicted a local cursor move forwards
        // by one character, and we may receive the response to the prior update after
        // we have rendered that, and then shortly receive the most recent response.
        // The result of that is that the cursor moves right one, left one and then
        // finally right one in quick succession.
        // If the delta was not from an input event then we trust it; this is most
        // like due to a unilateral movement by the application on the other end.
        if delta.input_serial.is_none()
            || delta.input_serial.unwrap_or(InputSerial::empty()) >= self.input_serial
        {
            self.cursor_position = delta.cursor_position;
        }
        self.dimensions = delta.dimensions;
        self.title = delta.title;
        self.working_dir = delta.working_dir.map(Into::into);
        log::trace!(
            "server says: seqno from {} -> {} for local_pane_id={}",
            self.seqno,
            delta.seqno,
            self.local_pane_id
        );
        self.seqno = delta.seqno;

        let config = configuration();
        self.lines.resize(line_capacity(
            config.scrollback_lines,
            self.dimensions.viewport_rows,
        ));
        for (stable_row, mut line) in bonus_lines {
            log::trace!("bonus line {} seqno={}", stable_row, line.current_seqno());
            line.scan_and_create_hyperlinks(&config.hyperlink_rules);
            self.lines.put(stable_row, LineEntry::Line(line.into()));
            self.hydrated_rows.add(stable_row);
            dirty.remove(stable_row);
        }

        log::trace!(
            "apply_changes_to_surface: Generate PaneOutput event for local={}",
            self.local_pane_id
        );
        Mux::get().notify(mux::MuxNotification::PaneOutput(self.local_pane_id));

        let mut to_fetch = RangeSet::new();
        log::trace!("dirty as of seq {} -> {:?}", delta.seqno, dirty);
        for r in dirty.iter() {
            for stable_row in r.clone() {
                // If a line is in the (probable) viewport region,
                // then we'll likely want to fetch it.
                // If it is outside that region, remove it from our cache
                // so that we'll fetch it on demand later.
                let fetchable = stable_row >= delta.dimensions.physical_top;
                let prior = self.lines.pop(&stable_row);
                let prior_kind = prior.as_ref().map(|e| e.kind());
                if !fetchable {
                    log::trace!("make {} stale bcos not fetchable", stable_row);
                    self.make_stale(stable_row);
                    continue;
                }
                to_fetch.add(stable_row);
                let entry = match prior {
                    Some(LineEntry::Fetching(_)) | None => LineEntry::Fetching(now),
                    Some(LineEntry::LineAndFetching(old, ..))
                    | Some(LineEntry::TextOnly(old))
                    | Some(LineEntry::Stale(old))
                    | Some(LineEntry::Line(old)) => LineEntry::LineAndFetching(old, now),
                };
                log::trace!(
                    "row {} {:?} -> {:?} due to dirty and IN viewport",
                    stable_row,
                    prior_kind,
                    entry.kind()
                );
                self.lines.put(stable_row, entry);
            }
        }
        if !to_fetch.is_empty() {
            if self.fetch_limiter.non_blocking_admittance_check(1) {
                self.schedule_fetch_lines(to_fetch, now);
            } else {
                log::warn!(
                    "exceeded fetch throttle, drop {:?} and mark stale",
                    to_fetch
                );
                for r in to_fetch.iter() {
                    for stable_row in r.clone() {
                        self.make_stale(stable_row);
                    }
                }
            }
        }
    }

    pub fn make_all_stale(&mut self) {
        self.lines.resize(line_capacity(
            configuration().scrollback_lines,
            self.dimensions.viewport_rows,
        ));
        stale_all_entries(&mut self.lines);
        self.hydrated_rows = RangeSet::new();
        self.layout_generation = self.layout_generation.wrapping_add(1);
    }

    fn make_stale(&mut self, stable_row: StableRowIndex) {
        match self.lines.pop(&stable_row) {
            Some(LineEntry::Stale(old))
            | Some(LineEntry::TextOnly(old))
            | Some(LineEntry::Line(old))
            | Some(LineEntry::LineAndFetching(old, _)) => {
                self.lines.put(stable_row, LineEntry::Stale(old));
            }
            Some(LineEntry::Fetching(_)) | None => {}
        }
    }

    fn schedule_fetch_lines(&mut self, to_fetch: RangeSet<StableRowIndex>, now: Instant) {
        if to_fetch.is_empty() || self.dead {
            return;
        }

        let local_pane_id = self.local_pane_id;
        let generation = self.layout_generation;
        log::trace!(
            "will fetch lines {:?} for remote tab id {} at {:?}",
            to_fetch,
            self.remote_pane_id,
            now,
        );

        let client = Arc::clone(&self.client);
        let remote_pane_id = self.remote_pane_id;

        promise::spawn::spawn(async move {
            let result = client
                .client
                .get_lines(GetLines {
                    pane_id: remote_pane_id,
                    lines: to_fetch.clone().into(),
                })
                .await;

            let result = match result {
                Ok(result) => {
                    Ok(hydrate_lines(Arc::clone(&client), remote_pane_id, result.lines).await)
                }
                Err(err) => Err(err),
            };
            Self::apply_lines(local_pane_id, result, to_fetch, now, generation)
        })
        .detach();
    }

    fn apply_lines(
        local_pane_id: PaneId,
        result: anyhow::Result<FetchedRows>,
        to_fetch: RangeSet<StableRowIndex>,
        now: Instant,
        generation: u64,
    ) -> anyhow::Result<()> {
        let mux = Mux::get();
        let pane = mux
            .get_pane(local_pane_id)
            .ok_or_else(|| anyhow!("no such tab {}", local_pane_id))?;
        if let Some(client_tab) = pane.downcast_ref::<ClientPane>() {
            let renderable = client_tab.renderable.lock();
            let mut inner_guard = renderable.inner.borrow_mut();
            let inner = &mut *inner_guard;
            let config = configuration();
            apply_fetch_batch(
                &mut inner.lines,
                inner.seqno,
                inner.layout_generation,
                &mut inner.hydrated_rows,
                result,
                &to_fetch,
                now,
                generation,
                &config.hyperlink_rules,
            );
        }
        log::trace!(
            "Generate PaneOutput event for local_pane_id={}",
            local_pane_id
        );
        mux.notify(mux::MuxNotification::PaneOutput(local_pane_id));
        Ok(())
    }

    fn poll(&mut self) -> anyhow::Result<()> {
        if self.poll_in_progress.load(Ordering::SeqCst) {
            // We have a poll in progress
            return Ok(());
        }

        if self.last_poll.elapsed() < self.poll_interval {
            return Ok(());
        }

        let interval = self.poll_interval;
        let interval = (interval + interval).min(MAX_POLL_INTERVAL);
        self.poll_interval = interval;

        self.last_poll = Instant::now();
        self.poll_in_progress.store(true, Ordering::SeqCst);
        let remote_pane_id = self.remote_pane_id;
        let local_pane_id = self.local_pane_id;
        let client = Arc::clone(&self.client);
        promise::spawn::spawn(async move {
            let alive = match client
                .client
                .get_pane_render_changes(GetPaneRenderChanges {
                    pane_id: remote_pane_id,
                })
                .await
            {
                Ok(resp) => resp.is_alive,
                // if we got a timeout on a reconnectable, don't
                // consider the tab to be dead; that helps to
                // avoid having a tab get shuffled around
                Err(_) => client.client.is_reconnectable,
            };

            let mux = Mux::get();
            let tab = mux
                .get_pane(local_pane_id)
                .ok_or_else(|| anyhow!("no such tab {}", local_pane_id))?;
            if let Some(client_tab) = tab.downcast_ref::<ClientPane>() {
                let renderable = client_tab.renderable.lock();
                let mut inner = renderable.inner.borrow_mut();

                inner.dead = !alive;
                inner.last_recv_time = Instant::now();
                inner.poll_in_progress.store(false, Ordering::SeqCst);
            }
            Ok::<(), anyhow::Error>(())
        })
        .detach();
        Ok(())
    }
}

pub(super) fn immediate_rows(
    packet: SerializedLines,
) -> (Vec<(StableRowIndex, Line)>, RangeSet<StableRowIndex>) {
    let (mut lines, cells) = packet.extract_data();
    let mut retry = RangeSet::new();
    for cell in cells {
        retry.add(cell.line_idx);
    }
    if !retry.is_empty() {
        lines.retain(|(row, _)| !retry.contains(*row));
    }
    (lines, retry)
}

// A Kitty ID refers to mutable data within a pane. The server uses the
// creation hash to locate the cell even after editing its pixels, so it
// cannot identify the current contents or another image with the same seed.
type ImageSource = ([u8; 32], Option<u32>);

struct FetchedRows {
    lines: Vec<(StableRowIndex, Line)>,
    text_only: RangeSet<StableRowIndex>,
}

fn received_image(
    cache: &mut LruCache<ImageSource, Arc<ImageData>>,
    source: ImageSource,
    data: Arc<ImageData>,
) -> Arc<ImageData> {
    // The wire hash identifies the image at creation. Compare the
    // received revision, including dimensions and animation timing,
    // before sharing storage with a previously fetched row.
    if let Some(prior) = cache.get(&source) {
        if Arc::ptr_eq(prior, &data) || *prior.data() == *data.data() {
            return Arc::clone(prior);
        }
    }
    let current = if source.1.is_some() && data.data().compute_hash() != data.hash() {
        Arc::new(ImageData::with_data(data.data().clone()))
    } else {
        data
    };
    cache.put(source, Arc::clone(&current));
    current
}

fn sources_to_fetch(
    pane_id: PaneId,
    cells: &[SerializedImageCell],
    cache: &mut LruCache<ImageSource, Arc<ImageData>>,
) -> (
    HashMap<ImageSource, GetImageCell>,
    HashMap<ImageSource, Arc<ImageData>>,
) {
    let mut requests = HashMap::new();
    let mut ready = HashMap::new();
    // The server can only distinguish images at one coordinate by hash.
    // If two IDs overlap, only an unambiguous cell can supply their data.
    let mut locations = HashMap::new();
    for cell in cells {
        let candidate = locations
            .entry((cell.line_idx, cell.cell_idx, cell.data_hash))
            .or_insert(Some(cell.image_id));
        if *candidate != Some(cell.image_id) {
            *candidate = None;
        }
    }
    for im in cells {
        let source = (im.data_hash, im.image_id);
        if im.image_id.is_none() {
            if let Some(data) = cache.get(&source) {
                ready.entry(source).or_insert_with(|| Arc::clone(data));
                continue;
            }
        }
        if locations[&(im.line_idx, im.cell_idx, im.data_hash)].is_some() {
            requests.entry(source).or_insert_with(|| GetImageCell {
                pane_id,
                line_idx: im.line_idx,
                cell_idx: im.cell_idx,
                data_hash: im.data_hash,
            });
        }
    }
    (requests, ready)
}

async fn hydrate_lines(
    client: Arc<ClientInner>,
    pane_id: PaneId,
    serialized_lines: SerializedLines,
) -> FetchedRows {
    let (lines, mut image_cells) = serialized_lines.extract_data();
    if image_cells.is_empty() {
        return FetchedRows {
            lines,
            text_only: RangeSet::new(),
        };
    }

    let (requests, mut ready) =
        sources_to_fetch(pane_id, &image_cells, &mut client.images.lock().unwrap());
    let text_only = exclude_ambiguous(&mut image_cells, &requests, &ready);
    for (source, request) in requests {
        match client.client.get_image_cell(request).await {
            Ok(GetImageCellResponse {
                pane_id: owner,
                data: Some(data),
            }) if owner == pane_id && data.hash() == source.0 => {
                let current = received_image(&mut client.images.lock().unwrap(), source, data);
                ready.insert(source, current);
            }
            Ok(_) => log::debug!("image cell changed while its data was being fetched"),
            Err(err) => log::error!("failed to retrieve image {err:#}"),
        }
    }
    let (lines, _) = restore_images(lines, image_cells, &ready);
    FetchedRows { lines, text_only }
}

// Keep text when the protocol cannot address a particular image. A
// requestable cell that changed during its RPC still takes the retry path.
fn exclude_ambiguous(
    cells: &mut Vec<SerializedImageCell>,
    requests: &HashMap<ImageSource, GetImageCell>,
    ready: &HashMap<ImageSource, Arc<ImageData>>,
) -> RangeSet<StableRowIndex> {
    let mut unresolved = RangeSet::new();
    cells.retain(|c| {
        let key = (c.data_hash, c.image_id);
        if requests.contains_key(&key) || ready.contains_key(&key) {
            true
        } else {
            unresolved.add(c.line_idx);
            false
        }
    });
    unresolved
}

fn restore_images(
    lines: Vec<(StableRowIndex, Line)>,
    image_cells: Vec<SerializedImageCell>,
    data_by_source: &HashMap<ImageSource, Arc<ImageData>>,
) -> (Vec<(StableRowIndex, Line)>, RangeSet<StableRowIndex>) {
    let mut line_by_idx = HashMap::new();
    for (line_idx, line) in lines {
        line_by_idx.insert(line_idx, line);
    }

    let mut retry = RangeSet::new();
    for im in image_cells {
        let target = line_by_idx
            .get_mut(&im.line_idx)
            .and_then(|line| line.cells_mut_for_attr_changes_only().get_mut(im.cell_idx));
        let (Some(cell), Some(data)) = (target, data_by_source.get(&(im.data_hash, im.image_id)))
        else {
            if line_by_idx.remove(&im.line_idx).is_some() {
                retry.add(im.line_idx);
            }
            continue;
        };
        cell.attrs_mut()
            .restore_image(Box::new(ImageCell::with_z_index(
                im.top_left,
                im.bottom_right,
                Arc::clone(data),
                im.z_index,
                im.padding_left,
                im.padding_top,
                im.padding_right,
                im.padding_bottom,
                im.image_id,
                im.placement_id,
            )));
    }
    (line_by_idx.into_iter().collect(), retry)
}

fn cached_text(cache: &LruCache<StableRowIndex, LineEntry>, range: Range<StableRowIndex>) -> bool {
    range
        .into_iter()
        .all(|row| !matches!(cache.peek(&row), None | Some(LineEntry::Fetching(_))))
}

// Drawing a viewport used to read the row above it while scanning
// hyperlinks. Keep that row warm for scrolling, but never evict a line
// in the requested range. Read the visible rows first so they are MRU.
fn prefetch_previous(
    cache: &mut LruCache<StableRowIndex, LineEntry>,
    lines: Range<StableRowIndex>,
    viewport_rows: usize,
    scrollback_top: StableRowIndex,
    now: Instant,
    fetch: &mut RangeSet<StableRowIndex>,
) {
    if lines.start <= scrollback_top
        || viewport_rows == 0
        || viewport_rows >= cache.cap().get()
        || lines.len() != viewport_rows
    {
        return;
    }
    let row = lines.start - 1;
    if !cache.contains(&row) {
        cache.put(row, LineEntry::Fetching(now));
        fetch.add(row);
    }
}

impl RenderableState {
    pub fn get_cursor_position(&self) -> StableCursorPosition {
        self.inner.borrow().cursor_position
    }

    pub(crate) fn has_current_lines(
        &self,
        lines: Range<StableRowIndex>,
        seqno: SequenceNo,
        images: mux::pane::ImageRequirement,
    ) -> bool {
        let inner = self.inner.borrow();
        !inner.dead && inner.seqno == seqno && current_rows(&inner.lines, lines, seqno, images)
    }

    pub(crate) fn prepare_scrollback(&self, lines: Range<StableRowIndex>) -> bool {
        {
            let inner = self.inner.borrow();
            if inner.dead || cached_text(&inner.lines, lines.clone()) {
                return true;
            }
        }
        // A fetch completion invalidates the window. Never present the
        // placeholders get_lines returns while scheduling the request.
        self.get_lines(lines);
        false
    }

    pub fn get_lines(&self, lines: Range<StableRowIndex>) -> (StableRowIndex, Vec<Line>) {
        let mut inner = self.inner.borrow_mut();
        let mut result = vec![];
        let mut to_fetch = RangeSet::new();
        let now = Instant::now();

        for idx in lines.clone() {
            let entry = match inner.lines.pop(&idx) {
                Some(LineEntry::Line(line)) => {
                    result.push(line.clone());
                    if line.changed_since(inner.seqno) {
                        to_fetch.add(idx);
                        LineEntry::Stale(line)
                    } else {
                        LineEntry::Line(line)
                    }
                }
                Some(LineEntry::LineAndFetching(line, then)) => {
                    result.push(line.clone());
                    LineEntry::LineAndFetching(line, then)
                }
                Some(LineEntry::TextOnly(line)) => {
                    result.push(line.clone());
                    LineEntry::TextOnly(line)
                }
                Some(LineEntry::Fetching(then)) => {
                    result.push(Line::with_width(inner.dimensions.cols, SEQ_ZERO));
                    LineEntry::Fetching(then)
                }
                Some(LineEntry::Stale(line)) => {
                    result.push(line.clone());
                    to_fetch.add(idx);
                    LineEntry::LineAndFetching(line, now)
                }
                None => {
                    result.push(Line::with_width(inner.dimensions.cols, SEQ_ZERO));
                    to_fetch.add(idx);
                    LineEntry::Fetching(now)
                }
            };

            if inner.client.overlay_lag_indicator && idx == inner.dimensions.physical_top {
                if inner.is_tardy() {
                    let status = format!(
                        "wezterm: {:.0?}⏳since last response",
                        inner.last_recv_time.elapsed()
                    );
                    // Right align it in the tab
                    let col = inner
                        .dimensions
                        .cols
                        .saturating_sub(wezterm_term::unicode_column_width(&status, None));

                    let mut attr = CellAttributes::default();
                    attr.set_foreground(AnsiColor::White);
                    attr.set_background(AnsiColor::Blue);

                    result
                        .last_mut()
                        .unwrap()
                        .overlay_text_with_attribute(col, &status, attr, SEQ_ZERO);
                }
            }

            inner.lines.put(idx, entry);
        }

        let dimensions = inner.dimensions;
        prefetch_previous(
            &mut inner.lines,
            lines.clone(),
            dimensions.viewport_rows,
            dimensions.scrollback_top,
            now,
            &mut to_fetch,
        );
        log::trace!(
            "get_lines: {:?}, num result lines={}, will fetch {:?}",
            lines,
            result.len(),
            to_fetch
        );

        inner.schedule_fetch_lines(to_fetch, now);
        (lines.start, result)
    }

    pub fn get_current_seqno(&self) -> SequenceNo {
        self.inner.borrow().seqno
    }

    pub fn get_changed_since(
        &self,
        lines: Range<StableRowIndex>,
        seqno: SequenceNo,
    ) -> RangeSet<StableRowIndex> {
        let mut inner = self.inner.borrow_mut();
        if let Err(err) = inner.poll() {
            // We allow for BrokenPromise here for now; for a TLS backed
            // session it indicates that we'll retry.  For a local unix
            // domain session it is terminal... but we will detect that
            // terminal condition elsewhere
            if let Err(err) = err.downcast::<BrokenPromise>() {
                log::error!("remote tab poll failed: {}, marking as dead", err);
                inner.dead = true;
            }
        }

        let mut result = RangeSet::new();
        for r in lines {
            match inner.lines.get(&r) {
                None => {
                    result.add(r);
                }
                Some(
                    LineEntry::Line(line)
                    | LineEntry::TextOnly(line)
                    | LineEntry::Stale(line)
                    | LineEntry::LineAndFetching(line, _),
                ) if line.changed_since(seqno) => {
                    result.add(r);
                }
                _ => {}
            }
        }

        // If we're behind receiving an update, invalidate the top row so
        // that the indicator will update in a more timely fashion
        if inner.is_tardy() {
            // ... but take care to avoid always reporting it as dirty, so
            // that we don't end up busy looping just to repaint it
            if inner.last_late_dirty.elapsed() >= Duration::from_secs(1) {
                result.add(inner.dimensions.physical_top);
                inner.last_late_dirty = Instant::now();
            }
        }

        if !result.is_empty() {
            log::trace!("get_changed_since: {} -> {:?}", seqno, result);
        }

        result
    }

    pub fn get_dimensions(&self) -> RenderableDimensions {
        self.inner.borrow().dimensions
    }
}

fn stale_all_entries(cache: &mut LruCache<StableRowIndex, LineEntry>) {
    let mut lines = LruCache::new(cache.cap());
    while let Some((stable_row, entry)) = cache.pop_lru() {
        let entry = match entry {
            LineEntry::Stale(old)
            | LineEntry::TextOnly(old)
            | LineEntry::Line(old)
            | LineEntry::LineAndFetching(old, _) => LineEntry::Stale(old),
            LineEntry::Fetching(_) => continue,
        };
        lines.put(stable_row, entry);
    }
    *cache = lines;
}

fn revert_in_flight(
    cache: &mut LruCache<StableRowIndex, LineEntry>,
    to_fetch: &RangeSet<StableRowIndex>,
    now: Instant,
) {
    for r in to_fetch.iter() {
        for stable_row in r.clone() {
            let entry = match cache.pop(&stable_row) {
                Some(LineEntry::Fetching(then)) if then == now => continue,
                Some(LineEntry::LineAndFetching(line, then)) if then == now => {
                    LineEntry::Stale(line)
                }
                Some(entry) => entry,
                None => continue,
            };
            cache.put(stable_row, entry);
        }
    }
}

fn apply_fetch_batch(
    cache: &mut LruCache<StableRowIndex, LineEntry>,
    seqno: SequenceNo,
    layout_generation: u64,
    hydrated_rows: &mut RangeSet<StableRowIndex>,
    result: anyhow::Result<FetchedRows>,
    to_fetch: &RangeSet<StableRowIndex>,
    now: Instant,
    generation: u64,
    hyperlink_rules: &[termwiz::hyperlink::Rule],
) {
    match result {
        Ok(FetchedRows { lines, text_only }) => {
            if layout_generation != generation {
                log::trace!(
                    "discarding stale fetch for {:?} (gen {} != current {})",
                    to_fetch,
                    generation,
                    layout_generation
                );
                revert_in_flight(cache, to_fetch, now);
                return;
            }
            log::trace!("fetch complete for {:?} at {:?}", to_fetch, now);
            // Image restoration can reorder the reply. Match ordered
            // rows in one pass so each removal need not rescan all
            // remaining ranges.
            let mut lines = lines;
            lines.sort_by_key(|(row, _)| *row);
            let mut received = lines.into_iter().peekable();
            let mut missing = RangeSet::new();
            for stable_row in to_fetch.iter_values() {
                while received.next_if(|(row, _)| *row < stable_row).is_some() {}
                let Some((_, mut line)) = received.next_if(|(row, _)| *row == stable_row) else {
                    missing.add(stable_row);
                    continue;
                };
                line.scan_and_create_hyperlinks(hyperlink_rules);
                let entry = match cache.pop(&stable_row) {
                    Some(LineEntry::LineAndFetching(_, then)) | Some(LineEntry::Fetching(then))
                        if now == then =>
                    {
                        line.update_last_change_seqno(seqno);
                        if text_only.contains(stable_row) {
                            hydrated_rows.remove(stable_row);
                            LineEntry::TextOnly(line.into())
                        } else {
                            hydrated_rows.add(stable_row);
                            LineEntry::Line(line.into())
                        }
                    }
                    Some(e) => {
                        cache.put(stable_row, e);
                        continue;
                    }
                    None => continue,
                };
                cache.put(stable_row, entry);
            }
            // A clamped or incomplete response cannot finish a later
            // request for the same index. Release only our own markers.
            revert_in_flight(cache, &missing, now);
        }
        Err(err) => {
            log::error!("get_lines failed: {}", err);
            revert_in_flight(cache, to_fetch, now);
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;

    fn fetched(lines: Vec<(StableRowIndex, Line)>) -> anyhow::Result<FetchedRows> {
        Ok(FetchedRows {
            lines,
            text_only: RangeSet::new(),
        })
    }

    fn test_line(text: &str) -> Line {
        Line::from_text(text, &CellAttributes::default(), SEQ_ZERO, None)
    }

    #[test]
    fn a_partial_reply_retries_only_its_unanswered_rows() {
        let mut cache = LruCache::unbounded();
        let now = Instant::now();
        let newer = now + Duration::from_millis(1);
        cache.put(10, LineEntry::Fetching(now));
        cache.put(
            11,
            LineEntry::LineAndFetching(test_line("old image").into(), now),
        );
        cache.put(12, LineEntry::Fetching(newer));
        cache.put(13, LineEntry::Fetching(now));
        let mut requested = RangeSet::new();
        requested.add_range(10..13);
        let mut covered = RangeSet::new();
        apply_fetch_batch(
            &mut cache,
            SEQ_ZERO,
            9,
            &mut covered,
            fetched(vec![
                (10, test_line("")),
                (12, test_line("late")),
                (13, test_line("clamped")),
            ]),
            &requested,
            now,
            9,
            &[],
        );
        assert!(covered.contains(10));
        assert!(!covered.contains(11));
        assert!(!covered.contains(12));
        assert!(!covered.contains(13));
        assert!(matches!(cache.peek(&11), Some(LineEntry::Stale(_))));
        assert!(matches!(cache.peek(&12),Some(LineEntry::Fetching(t)) if *t==newer));
        assert!(matches!(cache.peek(&13),Some(LineEntry::Fetching(t)) if *t==now));
        cache.put(11, LineEntry::Fetching(newer));
        requested.remove(10);
        apply_fetch_batch(
            &mut cache,
            SEQ_ZERO,
            9,
            &mut covered,
            fetched(vec![(11, test_line("reloaded")), (12, test_line("new"))]),
            &requested,
            newer,
            9,
            &[],
        );
        assert!(viewport_covered(&covered, 10, 3));
    }

    #[test]
    fn resizing_past_the_cache_floor_keeps_the_whole_viewport() {
        let mut cache = LruCache::new(line_capacity(0, 128));
        for height in [128, 129, 164, 128] {
            cache.resize(line_capacity(0, height));
            let now = Instant::now();
            let mut requested = RangeSet::new();
            requested.add_range(0..height as isize);
            let mut covered = RangeSet::new();
            let reply = requested
                .iter_values()
                .map(|idx| {
                    cache.put(idx, LineEntry::Fetching(now));
                    (idx, test_line("visible"))
                })
                .collect();
            apply_fetch_batch(
                &mut cache,
                SEQ_ZERO,
                1,
                &mut covered,
                fetched(reply),
                &requested,
                now,
                1,
                &[],
            );
            assert_eq!(cache.len(), height);
            assert!(requested
                .iter_values()
                .all(|i| matches!(cache.peek(&i), Some(LineEntry::Line(_)))));
            assert!(viewport_covered(&covered, 0, height));
        }
        assert_eq!(line_capacity(1000, 129).get(), 1000);
    }

    #[test]
    fn reordered_image_rows_are_applied_in_requested_order() {
        let (mut rows, cells, data) = row_with_image();
        for i in 12..522 {
            rows.push((i, test_line("row")));
        }
        rows.reverse();
        let (mut reply, retry) =
            restore_images(rows, cells, &HashMap::from([((data.hash(), None), data)]));
        assert!(retry.is_empty());
        // A later window's data and a missing row must not be installed.
        reply.retain(|(i, _)| *i != 14);
        reply.push((900, test_line("outside")));
        reply.sort_by_key(|(index, _)| std::cmp::Reverse(*index));
        let now = Instant::now();
        let mut cache = LruCache::new(NonZeroUsize::new(512).unwrap());
        let mut want = RangeSet::new();
        want.add_range(10..522);
        for row in want.iter_values() {
            cache.put(row, LineEntry::Fetching(now));
        }
        let mut covered = RangeSet::new();
        apply_fetch_batch(
            &mut cache,
            SEQ_ZERO,
            3,
            &mut covered,
            fetched(reply),
            &want,
            now,
            3,
            &[],
        );
        assert_eq!(covered.len(), 511);
        assert!(!covered.contains(14));
        assert!(cache.peek(&14).is_none() && cache.peek(&900).is_none());
        assert!(
            matches!(cache.peek(&11),Some(LineEntry::Line(line)) if line.get_cell(1).unwrap().attrs().images().is_some())
        );
        assert_eq!(cache.peek_lru().map(|(row, _)| *row), Some(10));
    }

    fn row_with_image() -> (
        Vec<(StableRowIndex, Line)>,
        Vec<SerializedImageCell>,
        Arc<ImageData>,
    ) {
        use termwiz::image::{ImageDataType, TextureCoordinate};
        let data = Arc::new(ImageData::with_data(ImageDataType::new_single_frame(
            1,
            1,
            vec![10, 20, 30, 255],
        )));
        let mut line = test_line("ab");
        let cell = &mut line.cells_mut_for_attr_changes_only()[1];
        cell.attrs_mut().attach_image(Box::new(ImageCell::new(
            TextureCoordinate::new_f32(0., 0.),
            TextureCoordinate::new_f32(1., 1.),
            Arc::clone(&data),
        )));
        let (rows, cells) =
            SerializedLines::from(vec![(10, test_line("plain")), (11, line)]).extract_data();
        assert_eq!(cells.len(), 1);
        (rows, cells, data)
    }
    #[test]
    fn image_stacking_survives_a_fetched_row() {
        let (rows, mut cells, data) = row_with_image();
        let first = cells.pop().unwrap();
        let mut ready = HashMap::new();
        let order = [(0, 92), (1, 35), (1, 84), (1, 20), (2, 32)];
        for (z_index, id) in order {
            let mut cell = first.clone();
            cell.image_id = Some(id);
            cell.z_index = z_index;
            ready.insert((data.hash(), Some(id)), Arc::clone(&data));
            cells.push(cell);
        }
        let (rows, retry) = restore_images(rows, cells, &ready);
        assert!(retry.is_empty());
        let row = &rows.iter().find(|(idx, _)| *idx == 11).unwrap().1;
        let actual = row
            .get_cell(1)
            .unwrap()
            .attrs()
            .images()
            .unwrap()
            .into_iter()
            .map(|im| (im.z_index(), im.image_id().unwrap()))
            .collect::<Vec<_>>();
        assert_eq!(actual, order);
    }

    #[test]
    fn image_rows_are_pending_before_later_output_can_arrive() {
        let (_, _, pixels) = row_with_image();
        let mut image = test_line("tile");
        image.cells_mut_for_attr_changes_only()[0]
            .attrs_mut()
            .attach_image(Box::new(ImageCell::new(
                termwiz::image::TextureCoordinate::new_f32(0., 0.),
                termwiz::image::TextureCoordinate::new_f32(1., 1.),
                pixels,
            )));
        let message = SerializedLines::from(vec![(3, image), (4, test_line("now"))]);
        let (text, retry) = immediate_rows(message);
        assert_eq!(text, vec![(4, test_line("now"))]);
        assert_eq!(retry.iter_values().collect::<Vec<_>>(), vec![3]);
    }

    #[test]
    fn mutable_images_fetch_the_current_owner_even_on_a_cache_hit() {
        let (_, mut cells, data) = row_with_image();
        let mut cache = LruCache::new(NonZeroUsize::new(1).unwrap());
        cache.put((data.hash(), None), data);
        let (requests, ready) = sources_to_fetch(4, &cells, &mut cache);
        assert!(requests.is_empty());
        assert_eq!(ready.len(), 1);
        cells[0].image_id = Some(12);
        let mut second = cells[0].clone();
        second.image_id = Some(13);
        second.line_idx += 1;
        cells.push(second);
        for pane in [4, 6] {
            let (requests, ready) = sources_to_fetch(pane, &cells, &mut cache);
            assert!(ready.is_empty());
            assert_eq!(requests.len(), 2);
            for im in &cells {
                let request = &requests[&(im.data_hash, im.image_id)];
                assert_eq!(request.pane_id, pane);
                assert_eq!(request.line_idx, im.line_idx);
            }
            cells.reverse();
        }
        // A hash alone cannot distinguish overlapping placements from
        // two IDs. Each needs a cell that resolves only its own image.
        cells[1].line_idx = cells[0].line_idx;
        let (requests, ready) = sources_to_fetch(6, &cells, &mut cache);
        assert!(ready.is_empty() && requests.is_empty());
    }

    #[test]
    fn a_jump_waits_for_real_rows_but_not_missing_image_pixels() {
        let mut cache = LruCache::new(NonZeroUsize::new(3).unwrap());
        cache.put(7, LineEntry::Line(test_line("").into()));
        cache.put(8, LineEntry::TextOnly(test_line("text").into()));
        assert!(cached_text(&cache, 7..9));
        assert!(!cached_text(&cache, 6..9));
        cache.put(6, LineEntry::Fetching(Instant::now()));
        assert!(!cached_text(&cache, 6..9));
        cache.put(6, LineEntry::Line(test_line("oldest").into()));
        assert!(cached_text(&cache, 6..9));
    }

    #[test]
    fn prefetched_history_never_displaces_the_visible_rows() {
        let now = Instant::now();
        for (slots, top, expected) in [(3, 0, true), (2, 0, false), (3, 7, false)] {
            let mut cache = LruCache::new(NonZeroUsize::new(slots).unwrap());
            for row in 7..9 {
                cache.put(row, LineEntry::Line(test_line("view").into()));
            }
            let mut fetch = RangeSet::new();
            prefetch_previous(&mut cache, 7..9, 2, top, now, &mut fetch);
            assert_eq!(fetch.contains(6), expected);
            assert_eq!(cache.contains(&6), expected);
            assert!(cache.contains(&7) && cache.contains(&8));
            let mut again = RangeSet::new();
            prefetch_previous(&mut cache, 7..9, 2, top, now, &mut again);
            assert!(again.is_empty());
        }
    }

    #[test]
    fn separate_fetches_share_only_equal_received_pixels() {
        let (_, _, a) = row_with_image();
        let (_, _, b) = row_with_image();
        let mut cache = LruCache::new(NonZeroUsize::new(4).unwrap());
        let key = (a.hash(), Some(1));
        let original = received_image(&mut cache, key, a);
        let again = received_image(&mut cache, key, b);
        assert!(Arc::ptr_eq(&original, &again));
        let (_, _, edited) = row_with_image();
        *edited.data() =
            termwiz::image::ImageDataType::new_single_frame(1, 1, vec![80, 60, 40, 255]);
        assert_eq!(edited.hash(), key.0);
        let current = received_image(&mut cache, key, edited);
        assert_ne!(current.hash(), original.hash());
        assert!(!Arc::ptr_eq(&original, &current));
        let (_, _, copy) = row_with_image();
        *copy.data() = current.data().clone();
        assert!(Arc::ptr_eq(
            &current,
            &received_image(&mut cache, key, copy)
        ));
    }

    #[test]
    fn ambiguous_images_keep_the_text_until_the_server_changes_the_row() {
        let (lines, mut cells, _) = row_with_image();
        cells[0].image_id = Some(5);
        let mut next = cells[0].clone();
        next.image_id = Some(7);
        cells.push(next);
        let mut images = LruCache::new(NonZeroUsize::new(4).unwrap());
        let (requests, ready) = sources_to_fetch(1, &cells, &mut images);
        let text_only = exclude_ambiguous(&mut cells, &requests, &ready);
        assert!(requests.is_empty() && cells.is_empty());
        let (lines, retry) = restore_images(lines, cells, &ready);
        assert!(retry.is_empty());
        let mut cache = LruCache::new(NonZeroUsize::new(2).unwrap());
        let mut wanted = RangeSet::new();
        wanted.add_range(10..12);
        let mut covered = wanted.clone();
        let now = Instant::now();
        for row in 10..12 {
            cache.put(row, LineEntry::Fetching(now));
        }
        apply_fetch_batch(
            &mut cache,
            SEQ_ZERO,
            1,
            &mut covered,
            Ok(FetchedRows { lines, text_only }),
            &wanted,
            now,
            1,
            &[],
        );
        assert!(covered.contains(10) && !covered.contains(11));
        let Some(LineEntry::TextOnly(line)) = cache.peek(&11) else {
            panic!("lost text")
        };
        assert_eq!(line.get_cell(1).unwrap().str(), "b");
        stale_all_entries(&mut cache);
        assert!(matches!(cache.peek(&11), Some(LineEntry::Stale(_))));
    }

    #[test]
    fn missing_image_data_does_not_certify_a_text_only_copy() {
        let (rows, cells, _) = row_with_image();
        let (rows, retry) = restore_images(rows, cells, &HashMap::new());
        assert!(retry.contains(11));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, 10);
    }
    #[test]
    fn invalid_image_position_requires_a_new_row() {
        let (rows, mut cells, data) = row_with_image();
        cells[0].cell_idx = usize::MAX;
        let (rows, retry) =
            restore_images(rows, cells, &HashMap::from([((data.hash(), None), data)]));
        assert!(retry.contains(11));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, 10);
    }
    #[test]
    fn complete_image_row_has_the_original_content() {
        let (rows, cells, data) = row_with_image();
        let (rows, retry) = restore_images(
            rows,
            cells,
            &HashMap::from([((data.hash(), None), data.clone())]),
        );
        assert!(retry.is_empty());
        assert_eq!(rows.len(), 2);
        let row = &rows.iter().find(|(r, _)| *r == 11).unwrap().1;
        let images = row.get_cell(1).unwrap().attrs().images().unwrap();
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].image_data().hash(), data.hash());
    }
    fn viewport_covered(
        hydrated: &RangeSet<StableRowIndex>,
        top: StableRowIndex,
        rows: usize,
    ) -> bool {
        rows > 0 && (top..top + rows as StableRowIndex).all(|r| hydrated.contains(r))
    }

    #[test]
    fn stale_in_flight_fetch_does_not_strand_viewport_ready() {
        let mut cache = LruCache::new(NonZeroUsize::new(16).unwrap());
        let t0 = Instant::now();
        cache.put(0, LineEntry::Fetching(t0));
        cache.put(1, LineEntry::LineAndFetching(test_line("old").into(), t0));

        stale_all_entries(&mut cache);
        let layout_generation = 1;
        let mut hydrated_rows = RangeSet::new();

        assert!(cache.get(&0).is_none(), "Fetching entry must be cleared");
        assert!(
            matches!(cache.get(&1), Some(LineEntry::Stale(_))),
            "LineAndFetching entry must revert to Stale"
        );

        let mut to_fetch = RangeSet::new();
        to_fetch.add_range(0..2);

        apply_fetch_batch(
            &mut cache,
            SEQ_ZERO,
            layout_generation,
            &mut hydrated_rows,
            fetched(vec![(0, test_line("gen0-0")), (1, test_line("gen0-1"))]),
            &to_fetch,
            t0,
            0,
            &[],
        );
        assert!(!viewport_covered(&hydrated_rows, 0, 2));
        assert!(cache.get(&0).is_none());
        assert!(matches!(cache.get(&1), Some(LineEntry::Stale(_))));

        let t1 = t0 + Duration::from_millis(5);
        cache.put(0, LineEntry::Fetching(t1));
        cache.put(1, LineEntry::LineAndFetching(test_line("old").into(), t1));
        apply_fetch_batch(
            &mut cache,
            SEQ_ZERO,
            layout_generation,
            &mut hydrated_rows,
            fetched(vec![(0, test_line("gen1-0")), (1, test_line("gen1-1"))]),
            &to_fetch,
            t1,
            1,
            &[],
        );
        assert!(viewport_covered(&hydrated_rows, 0, 2));
        assert!(matches!(cache.get(&0), Some(LineEntry::Line(_))));
        assert!(matches!(cache.get(&1), Some(LineEntry::Line(_))));
    }

    #[test]
    fn partial_fetch_does_not_mark_full_viewport_ready() {
        let mut cache = LruCache::new(NonZeroUsize::new(64).unwrap());
        let mut hydrated_rows = RangeSet::new();
        let t0 = Instant::now();
        cache.put(0, LineEntry::Fetching(t0));
        let mut one_row = RangeSet::new();
        one_row.add(0);

        apply_fetch_batch(
            &mut cache,
            SEQ_ZERO,
            1,
            &mut hydrated_rows,
            fetched(vec![(0, test_line("spinner"))]),
            &one_row,
            t0,
            1,
            &[],
        );
        assert!(!viewport_covered(&hydrated_rows, 0, 40));

        let mut rest = RangeSet::new();
        rest.add_range(1..40);
        for row in 1..40 {
            cache.put(row, LineEntry::Fetching(t0));
        }
        apply_fetch_batch(
            &mut cache,
            SEQ_ZERO,
            1,
            &mut hydrated_rows,
            fetched((1..40).map(|r| (r, test_line("row"))).collect()),
            &rest,
            t0,
            1,
            &[],
        );
        assert!(viewport_covered(&hydrated_rows, 0, 40));
    }

    #[test]
    fn failed_fetch_reverts_in_flight_entries_so_next_render_retries() {
        let mut cache = LruCache::new(NonZeroUsize::new(16).unwrap());
        let t0 = Instant::now();
        cache.put(0, LineEntry::Fetching(t0));
        cache.put(1, LineEntry::LineAndFetching(test_line("old").into(), t0));
        let mut to_fetch = RangeSet::new();
        to_fetch.add_range(0..2);
        let mut hydrated_rows = RangeSet::new();

        apply_fetch_batch(
            &mut cache,
            SEQ_ZERO,
            0,
            &mut hydrated_rows,
            Err(anyhow!("transient get_lines failure")),
            &to_fetch,
            t0,
            0,
            &[],
        );
        assert!(!viewport_covered(&hydrated_rows, 0, 2));
        assert!(cache.get(&0).is_none());
        assert!(matches!(cache.get(&1), Some(LineEntry::Stale(_))));
    }
}

#[cfg(test)]
mod row_coverage {
    use super::*;
    use mux::pane::ImageRequirement::{Available, Complete};

    #[test]
    fn unaddressable_images_allow_live_text_but_never_a_replacement() {
        let mut cache = LruCache::unbounded();
        let mut line = Line::from_text("visible", &Default::default(), 9, None);
        line.update_last_change_seqno(9);
        cache.put(1, LineEntry::Line(line.clone().into()));
        cache.put(2, LineEntry::TextOnly(line.clone().into()));
        assert!(current_rows(&cache, 1..3, 9, Available));
        assert!(!current_rows(&cache, 1..3, 9, Complete));
        assert!(!current_rows(&cache, 2..3, 8, Available));
        assert!(!current_rows(&cache, 1..4, 9, Available));
        for entry in [
            LineEntry::Fetching(Instant::now()),
            LineEntry::LineAndFetching(line.clone().into(), Instant::now()),
            LineEntry::Stale(line.clone().into()),
        ] {
            cache.put(2, entry);
            assert!(!current_rows(&cache, 1..3, 9, Available));
        }
        cache.put(2, LineEntry::Line(line.into()));
        assert!(current_rows(&cache, 1..3, 9, Complete));
    }

    #[test]
    fn only_current_cache_entries_count_even_if_the_requested_row_was_blank() {
        let mut cache = LruCache::unbounded();
        let now = Instant::now();
        let blank = Line::with_width(8, 0);
        cache.put(9, LineEntry::Line(blank.clone().into()));
        cache.put(10, LineEntry::Line(blank.clone().into()));
        assert!(current_rows(&cache, 9..11, 0, Complete));
        assert!(!current_rows(&cache, 8..10, 0, Complete));
        for state in [
            LineEntry::Fetching(now),
            LineEntry::LineAndFetching(blank.clone().into(), now),
            LineEntry::Stale(blank.clone().into()),
            LineEntry::Line(Line::with_width(8, 1).into()),
        ] {
            cache.put(10, state);
            assert!(!current_rows(&cache, 9..11, 0, Complete));
            assert!(current_rows(&cache, 9..10, 0, Complete));
        }
        cache.put(10, LineEntry::Line(blank.into()));
        assert!(current_rows(&cache, 9..11, 0, Complete));
    }
}

#[cfg(test)]
mod compressed_lines {
    use super::*;
    use crate::client::Client;
    use config::{TermConfig, UnixDomain};
    use mux::connui::ConnectionUI;
    use promise::spawn::block_on;
    use std::borrow::Cow;
    use termwiz::image::{ImageDataType, TextureCoordinate};
    use wezterm_term::{Terminal, TerminalSize};
    use wezterm_uds::UnixListener;

    const COLS: usize = 20;

    /// `name` keeps the sockets of tests that run at the same time apart
    fn renderable(name: &str) -> RenderableInner {
        let socket_path =
            std::env::temp_dir().join(format!("wezterm-{}-{}", std::process::id(), name));
        let _listener = UnixListener::bind(&socket_path).unwrap();
        let client = Client::new_unix_domain(
            None,
            &UnixDomain {
                socket_path: Some(socket_path.clone()),
                ..Default::default()
            },
            false,
            &mut ConnectionUI::new_headless(),
            true,
        )
        .unwrap();
        std::fs::remove_file(socket_path).unwrap();

        // Always predict the local echo
        let local_echo_threshold_ms = Some(0);
        RenderableInner::new(
            &Arc::new(ClientInner::new(0, client, local_echo_threshold_ms, false)),
            0,
            0,
            RenderableDimensions {
                cols: COLS,
                viewport_rows: 10,
                ..Default::default()
            },
            "",
            RateLimiter::new(|_| 1),
        )
    }

    /// The first `rows` rows that a terminal shows after printing `text`
    fn printed(text: &str, rows: usize) -> Vec<Line> {
        let mut term = Terminal::new(
            TerminalSize {
                cols: COLS,
                rows: 10,
                ..Default::default()
            },
            Arc::new(TermConfig::new()),
            "",
            "",
            Box::new(std::io::sink()),
        );
        term.advance_bytes(text);
        term.screen().lines_in_phys_range(0..rows)
    }

    /// Takes the lines through the wire format, as the server and the client do
    fn received(client: &Arc<ClientInner>, lines: Vec<Line>) -> Vec<(StableRowIndex, Line)> {
        let mut encoded = vec![];
        Pdu::GetLinesResponse(GetLinesResponse {
            pane_id: 0,
            lines: (0..)
                .zip(lines)
                .map(|(row, mut line)| {
                    line.compress_for_scrollback();
                    (row, line)
                })
                .collect::<Vec<_>>()
                .into(),
        })
        .encode(&mut encoded, 1)
        .unwrap();
        match Pdu::decode(encoded.as_slice()).unwrap().pdu {
            Pdu::GetLinesResponse(response) => {
                let mut lines =
                    block_on(hydrate_lines(Arc::clone(client), 0, response.lines)).lines;
                lines.sort_by_key(|(row, _)| *row);
                lines
            }
            pdu => panic!("unexpected {:?}", pdu),
        }
    }

    /// The server pushes `line` along with a change
    fn push(inner: &mut RenderableInner, row: StableRowIndex, line: Line) {
        // The mux is a process global that the tests of `domain` replace
        let _serial = crate::domain::test::SERIAL
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        Mux::set_mux(&Arc::new(Mux::new(None)));
        let unchanged = GetPaneRenderChangesResponse {
            pane_id: 0,
            mouse_grabbed: false,
            cursor_position: inner.cursor_position,
            dimensions: inner.dimensions,
            dirty_lines: vec![],
            title: String::new(),
            working_dir: None,
            bonus_lines: vec![].into(),
            input_serial: None,
            seqno: inner.seqno,
        };
        inner.apply_changes_to_surface(unchanged, vec![(row, line)]);
        Mux::shutdown();
    }

    /// The server answers the fetch of `row` that began at `start`
    fn complete_fetch(
        inner: &mut RenderableInner,
        row: StableRowIndex,
        line: Line,
        start: Instant,
    ) {
        let mut to_fetch = RangeSet::new();
        to_fetch.add(row);
        apply_fetch_batch(
            &mut inner.lines,
            line.current_seqno(),
            inner.layout_generation,
            &mut inner.hydrated_rows,
            Ok(FetchedRows {
                lines: vec![(row, line)],
                text_only: RangeSet::new(),
            }),
            &to_fetch,
            start,
            inner.layout_generation,
            &configuration().hyperlink_rules,
        );
    }

    fn is_compressed(line: &Line) -> bool {
        // Only the clustered form can lend out the text of the whole line
        matches!(line.as_str(), Cow::Borrowed(_))
    }

    fn cached(inner: &RenderableInner, row: StableRowIndex) -> &Line {
        match inner.lines.peek(&row) {
            Some(
                LineEntry::Line(line)
                | LineEntry::LineAndFetching(line, _)
                | LineEntry::Stale(line),
            ) => line,
            entry => panic!("row {} is {:?}", row, entry),
        }
    }

    #[test]
    fn lines_are_compressed_however_they_reach_the_cache() {
        let mut inner = renderable("compressed");
        let now = Instant::now();
        let (_, line) = received(
            &inner.client,
            printed("\x1b[38;2;1;2;3mred https://example.com", 1),
        )
        .remove(0);
        assert!(!is_compressed(&line));

        push(&mut inner, 0, line.clone());
        assert!(cached(&inner, 0).has_hyperlink());

        inner.lines.put(1, LineEntry::Fetching(now));
        complete_fetch(&mut inner, 1, line.clone(), now);

        inner
            .lines
            .put(2, LineEntry::LineAndFetching(line.clone().into(), now));
        complete_fetch(&mut inner, 2, line.clone(), now);

        inner.lines.put(3, LineEntry::Line(line.clone().into()));
        inner.cursor_position.y = 3;
        inner.predict_from_key_event(KeyCode::Char('R'), KeyModifiers::NONE);
        assert!(cached(&inner, 3).as_str().starts_with("Red"));

        inner
            .lines
            .put(4, LineEntry::LineAndFetching(line.clone().into(), now));
        inner.lines.put(5, LineEntry::Stale(line.clone().into()));
        inner.cursor_position.x = 0;
        inner.cursor_position.y = 4;
        inner.predict_from_paste("B\nblue");
        assert!(cached(&inner, 4).as_str().starts_with("Bed"));
        assert_eq!(cached(&inner, 5).as_str(), "blue");

        for row in 0..6 {
            assert!(is_compressed(cached(&inner, row)), "row {}", row);
        }
        inner.make_all_stale();
        for row in 0..6 {
            assert!(is_compressed(cached(&inner, row)), "stale row {}", row);
        }
    }

    /// The combining character joins the cell before it once the line is
    /// compressed, so the line has fewer cells than were predicted.
    #[test]
    fn a_predicted_combining_character_can_be_deleted() {
        for delete in [KeyCode::Backspace, KeyCode::Delete] {
            let mut inner = renderable("combining");
            inner
                .lines
                .put(0, LineEntry::Line(printed("$ ", 1).remove(0).into()));
            inner.cursor_position.x = 2;
            for key in [KeyCode::Char('e'), KeyCode::Char('\u{301}')] {
                inner.predict_from_key_event(key, KeyModifiers::NONE);
            }
            assert_eq!(cached(&inner, 0).as_str(), "$ e\u{301}");
            inner.cursor_position.x = cached(&inner, 0).len();
            if delete == KeyCode::Delete {
                inner.cursor_position.x -= 1;
            }

            inner.predict_from_key_event(delete, KeyModifiers::NONE);
            assert!(is_compressed(cached(&inner, 0)));
            assert!(cached(&inner, 0).as_str().starts_with("$ e"));
        }
    }

    #[test]
    fn a_cached_line_reads_back_as_the_server_has_it() {
        let mut inner = renderable("read-back");
        let mut lines = printed(
            concat!(
                "\x1b[38;2;1;2;3mtrue\x1b[48;2;4;5;6mcolor\x1b[0m \x1b[1;3;32mbold\x1b[0m\r\n",
                "\u{754c}\x1b[31m\u{754c}\u{754c}\x1b[0m e\u{301} \u{1f469}\u{200d}\u{1f4bb}\u{1f1fa}\u{1f1f8}\r\n",
                "\x1b]8;;https://example.com\x1b\\one\x1b]8;;\x1b\\ ",
                "\x1b]8;;https://example.com\x1b\\two\x1b]8;;\x1b\\\r\n",
                "blanks   \x1b[44m   \x1b[0m   \r\n",
                "\r\n",
                "image\r\n",
                "\x1b#6double width\r\n",
                "this row wraps at \u{754c} after a wide cell",
            ),
            9,
        );
        let image = Arc::new(ImageData::with_data(ImageDataType::new_single_frame(
            1,
            1,
            vec![10, 20, 30, 255],
        )));
        inner
            .client
            .images
            .lock()
            .unwrap()
            .put((image.hash(), None), Arc::clone(&image));
        lines[5].cells_mut_for_attr_changes_only()[1]
            .attrs_mut()
            .attach_image(Box::new(ImageCell::new(
                TextureCoordinate::new_f32(0., 0.),
                TextureCoordinate::new_f32(1., 1.),
                image,
            )));

        inner.seqno = 100;
        for (idx, line) in lines.iter_mut().enumerate() {
            line.update_last_change_seqno(50 + idx);
        }

        for (row, line) in received(&inner.client, lines.clone()) {
            push(&mut inner, row, line);
        }
        for line in &mut lines {
            line.scan_and_create_hyperlinks(&configuration().hyperlink_rules);
        }
        let state = RenderableState {
            inner: RefCell::new(inner),
        };
        let (_, read) = state.get_lines(0..9);

        assert!(lines[2].has_hyperlink());
        assert!(lines[7].last_cell_was_wrapped());
        for (row, (line, read)) in lines.iter().zip(&read).enumerate() {
            assert!(is_compressed(read), "row {}", row);
            assert_eq!(read.current_seqno(), 50 + row);
            assert_eq!(read.len(), line.len(), "row {}", row);
            assert_eq!(read.compute_shape_hash(), line.compute_shape_hash());
            let cells = |line: &Line| {
                line.visible_cells()
                    .map(|cell| (cell.cell_index(), cell.as_cell()))
                    .collect::<Vec<_>>()
            };
            assert_eq!(cells(read), cells(line), "row {}", row);
        }
    }
}

#[cfg(test)]
mod readiness {
    use super::*;
    use crate::client::Client;
    use mux::connui::ConnectionUI;
    use promise::spawn::SimpleExecutor;
    use wezterm_uds::UnixListener;

    fn renderable(viewport_rows: usize) -> RenderableInner {
        let socket_path =
            std::env::temp_dir().join(format!("wezterm-readiness-{}", std::process::id()));
        let _listener = UnixListener::bind(&socket_path).unwrap();
        let domain = config::UnixDomain {
            socket_path: Some(socket_path.clone()),
            ..Default::default()
        };
        let mut ui = ConnectionUI::new_headless();
        let client = Client::new_unix_domain(None, &domain, false, &mut ui, true).unwrap();
        std::fs::remove_file(socket_path).unwrap();
        RenderableInner::new(
            &Arc::new(ClientInner::new(0, client, None, false)),
            0,
            0,
            RenderableDimensions {
                cols: 8,
                viewport_rows,
                ..Default::default()
            },
            "",
            RateLimiter::new(|_| 1),
        )
    }

    /// The server sends `rows`, and says that the cursor is on row `cursor`.
    fn push(inner: &mut RenderableInner, cursor: StableRowIndex, rows: Range<StableRowIndex>) {
        let change = GetPaneRenderChangesResponse {
            pane_id: 0,
            mouse_grabbed: false,
            cursor_position: StableCursorPosition {
                y: cursor,
                ..inner.cursor_position
            },
            dimensions: inner.dimensions,
            dirty_lines: vec![],
            title: String::new(),
            working_dir: None,
            bonus_lines: vec![].into(),
            input_serial: None,
            seqno: inner.seqno,
        };
        let rows = rows.map(|row| (row, Line::with_width(8, SEQ_ZERO)));
        inner.apply_changes_to_surface(change, rows.collect());
    }

    #[test]
    fn a_loaded_row_stays_loaded_while_it_is_fetched_again() {
        // The mux is a process global that the tests of `domain` replace
        let _serial = crate::domain::test::SERIAL
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Fetches are queued here and never run.
        let _executor = SimpleExecutor::new();
        Mux::set_mux(&Arc::new(Mux::new(None)));
        let mut inner = renderable(3);
        push(&mut inner, 0, 0..2);
        assert!(!inner.viewport_ready(), "one row never came");
        push(&mut inner, 0, 2..3);
        assert!(inner.viewport_ready());

        // The server does not send the row that the cursor leaves.
        push(&mut inner, 1, 1..2);
        assert!(!matches!(inner.lines.peek(&0), Some(LineEntry::Line(_))));
        assert!(inner.viewport_ready(), "row 0 is fetched again");

        inner.make_all_stale();
        push(&mut inner, 2, 1..3);
        assert!(!inner.viewport_ready(), "row 0 is of the earlier layout");
        Mux::shutdown();
        // Drop the queued fetches on this thread. The next test that installs
        // a scheduler would drop them on its own, which ends the process.
        promise::spawn::set_schedulers(Box::new(drop), Box::new(drop));
    }
}
