//! Owner side of the private renderer connection. All blocking IO belongs on a
//! worker thread. AppKit only receives completed, validated images.
use crate::engine_protocol::*;
use anyhow::{bail, ensure, Context};
use mux::pane::ImageRequirement;
use std::os::unix::{io::OwnedFd, net::UnixStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

extern "C" {
    fn gui_verify_executable(path: *const std::ffi::c_char) -> bool;
}

#[derive(Debug, thiserror::Error)]
#[error("incompatible or unverified renderer")]
struct Incompatible;

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        // A child remains ours until reaped. Never rediscover it by PID.
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

struct Renderer {
    process: Process,
    inbox: Inbox,
    io: UnixStream,
    build: Identity,
    limit: u32,
    leases: std::collections::HashMap<u64, [std::sync::Weak<()>; SURFACE_COUNT]>,
    displayed: std::collections::HashMap<u64, (u64, crate::termwindow::scene::WindowScene)>,
}

impl Renderer {
    fn start(path: &Path, timeout: Duration, expected: Option<[u8; 32]>) -> anyhow::Result<Self> {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
        ensure!(
            unsafe { gui_verify_executable(name.as_ptr()) },
            Incompatible
        );
        let (mut io, child_end) = UnixStream::pair()?;
        io.set_read_timeout(Some(timeout))?;
        io.set_write_timeout(Some(timeout))?;
        let mut command = Command::new(path);
        command
            .arg("--gui-engine")
            .stdin(Stdio::from(OwnedFd::from(child_end)))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .env_clear();
        for name in ["HOME", "TMPDIR", "LANG"] {
            if let Some(v) = std::env::var_os(name) {
                command.env(name, v);
            }
        }
        let process = Process(command.spawn().context("start windowless renderer")?);
        drop(command);
        let (build, limit) = match receive::<Reply>(&mut io) {
            Ok(Reply::Hello {
                identity,
                texture_limit,
                bgra_srgb: true,
            }) if texture_limit > 0 && identity.accepts(path, expected) => {
                (identity, texture_limit)
            }
            Err(err) if err.is::<std::io::Error>() => return Err(err),
            _ => return Err(Incompatible.into()),
        };
        let inbox = Inbox::new(process.0.id())?;
        send(&mut io, &inbox.open_request())?;
        ensure!(
            matches!(receive::<Reply>(&mut io)?, Reply::Ready),
            "renderer did not open channel"
        );
        Ok(Self {
            process,
            inbox,
            io,
            build,
            limit,
            leases: Default::default(),
            displayed: Default::default(),
        })
    }

    fn swatch(&mut self, ticket: FrameTicket, rgb: [u8; 3]) -> anyhow::Result<Image> {
        ticket.extent.check(self.limit)?;
        send(&mut self.io, &Request::Swatch { ticket, rgb })?;
        ensure!(
            matches!(receive::<Reply>(&mut self.io)?,Reply::Image(t) if t==ticket),
            "wrong image reply"
        );
        self.inbox.take(ticket)
    }

    fn paint(
        &mut self,
        ticket: FrameTicket,
        scene: &crate::termwindow::scene::WindowScene,
    ) -> anyhow::Result<(Image, crate::termwindow::scene::FrameLayout)> {
        ticket.extent.check(self.limit)?;
        // One outstanding frame per view. A lease is released only
        // after the presenter has finished reading the IOSurface and
        // the owner has retired any retained or submitted frame.
        let leases = self.leases.entry(ticket.view).or_default();
        let surface = leases.iter().position(|lease| lease.strong_count() == 0);
        send(&mut self.io, &Request::Render { ticket, surface })?;
        let delta = scene.update(self.displayed.get(&ticket.view).map(|(n, s)| (*n, s)))?;
        write_body(&mut self.io, &delta)?;
        let reused = match receive::<Reply>(&mut self.io)? {
            Reply::Frame {
                ticket: reply,
                reused,
            } if reply == ticket && (!reused || surface.is_some()) => reused,
            _ => bail!("stale frame"),
        };
        log::trace!(target:"window::input_timing","renderer-target {}",usize::from(reused));
        let layout = read_body(&mut self.io)?;
        let image = self.inbox.take(ticket)?;
        if let Some(index) = surface {
            leases[index] = image.lease();
        }
        self.displayed
            .insert(ticket.view, (ticket.serial, delta.acknowledged(scene)));
        Ok((image, layout))
    }

    fn release_closed(&mut self, live: &[u64]) -> anyhow::Result<()> {
        let expired = self
            .displayed
            .keys()
            .copied()
            .filter(|v| !live.contains(v))
            .collect::<Vec<_>>();
        for view in expired {
            send(&mut self.io, &Request::Release { view })?;
            ensure!(
                matches!(receive::<Reply>(&mut self.io)?,Reply::Released{view:id} if id==view),
                "invalid view release"
            );
            self.displayed.remove(&view);
            self.leases.remove(&view);
        }
        Ok(())
    }

    fn close(mut self) -> anyhow::Result<()> {
        send(&mut self.io, &Request::Shutdown)?;
        ensure!(
            matches!(receive::<Reply>(&mut self.io)?, Reply::Closed),
            "missing renderer shutdown"
        );
        ensure!(
            self.process.0.wait()?.success(),
            "renderer failed on shutdown"
        );
        Ok(())
    }
}

/// Exercise the same identity checks and Metal path as a real launch without
/// loading user configuration or opening a window.
pub fn check_engine() -> anyhow::Result<()> {
    let path = std::env::current_exe()?.canonicalize()?;
    let mut renderer = Renderer::start(&path, Duration::from_secs(30), None)?;
    ensure!(
        renderer.build == Identity::running()?,
        "different renderer build"
    );
    let extent = Extent {
        width: 128,
        height: 96,
    };
    let ticket = FrameTicket {
        generation: 1,
        view: 1,
        serial: 1,
        extent,
    };
    let red = renderer.swatch(ticket, [255, 0, 0])?;
    let blue = renderer.swatch(
        FrameTicket {
            serial: 2,
            ..ticket
        },
        [0, 0, 255],
    )?;
    let child = renderer.process.0.id();
    renderer.close()?;
    ensure!(
        red.sample()? == [0, 0, 255, 255] && blue.sample()? == [255, 0, 0, 255],
        "wrong shared pixel"
    );
    println!(
        "Renderer {} returned independent red and blue images. Child exited.",
        child
    );
    Ok(())
}

pub fn check_scene() -> anyhow::Result<()> {
    let mut renderer = Renderer::start(
        &std::env::current_exe()?.canonicalize()?,
        Duration::from_secs(30),
        None,
    )?;
    let scene = crate::termwindow::scene::WindowScene::example();
    let ticket = FrameTicket {
        view: 1,
        serial: 1,
        generation: 1,
        extent: scene.extent,
    };
    let (image, _) = renderer.paint(ticket, &scene)?;
    let mut selected = scene.clone();
    selected.select_example();
    let (highlight, _) = renderer.paint(
        FrameTicket {
            serial: 2,
            ..ticket
        },
        &selected,
    )?;
    ensure!(
        image.different_pixels(&highlight)? > 0,
        "selection was not drawn"
    );
    let mut blank = scene.clone();
    blank.blank();
    let (empty, _) = renderer.paint(
        FrameTicket {
            serial: 3,
            ..ticket
        },
        &blank,
    )?;
    let (repeat, _) = renderer.paint(
        FrameTicket {
            serial: 4,
            ..ticket
        },
        &scene,
    )?;
    // Retain a separate reference through the same Mach transfer used for
    // frames. Read it only after the next completed render. The highlighted
    // surface must stay intact until its original owner releases it.
    let witness = Inbox::new(std::process::id())?;
    let Request::Open { mailbox } = witness.open_request() else {
        bail!("missing image mailbox")
    };
    Outbox::connect(mailbox)?.submit(&highlight, ticket.serial)?;
    let original = witness.take(ticket)?;
    ensure!(
        original.different_pixels(&image)? > 0,
        "live image overwritten"
    );
    drop(highlight);
    let (redrawn, _) = renderer.paint(
        FrameTicket {
            serial: 5,
            ..ticket
        },
        &scene,
    )?;
    ensure!(
        original.different_pixels(&redrawn)? == 0 && image.different_pixels(&redrawn)? == 0,
        "released image was not reused"
    );
    renderer.release_closed(&[])?;
    renderer.close()?;
    let changed = image.different_pixels(&empty)?;
    ensure!(
        changed > 0 && changed < (scene.extent.width * scene.extent.height) as usize,
        "terminal content missing"
    );
    ensure!(
        image.different_pixels(&repeat)? == 0,
        "restored terminal text differs"
    );
    println!("Terminal scene rendered: {changed} text pixels, restored exactly");
    Ok(())
}

// AppKit and Mux stay on the owner thread. The windowless child receives
// snapshots, never the application's callback objects or terminal endpoints.
mod control;
mod presentation;
mod worker;

use self::control::{Blocker, Endpoint, Fullscreen, Outcome, Report, Status};
use self::presentation::Layer;
use self::worker::{Event, PreparedFrame, Work, Worker};
use crate::termwindow::TermWindow;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Weak as SyncWeak};
use std::time::Instant;
use wezterm_client::domain::{ClientDomain, ClientInner};
use window::{InputMonitor, Window, WindowOps};

thread_local! {
    static HOST:RefCell<Option<WindowHost>>=const{RefCell::new(None)};
    static DISPATCHING_INPUT:std::cell::Cell<bool>=const{std::cell::Cell::new(false)};
    static DRIVE_QUEUED:std::cell::Cell<bool>=const{std::cell::Cell::new(false)};
    static RUNNING_TICKS:RefCell<BTreeSet<u64>>=const{RefCell::new(BTreeSet::new())};
}

fn operate(f: impl FnOnce(&mut WindowHost)) {
    HOST.with(|h| {
        if let Ok(mut owner) = h.try_borrow_mut() {
            if let Some(host) = owner.as_mut() {
                let previous = host.state();
                f(host);
                if previous != host.state() {
                    host.publish();
                }
            }
        }
    })
}

use crate::termwindow::keyevent::Key;
use crate::termwindow::scene::PointerCell;

type Sources = Vec<crate::termwindow::scene::RenderingSource>;
type PaneRef = SyncWeak<dyn mux::pane::Pane>;

// Kept on this side of the stream. Reusing a pane number, even for an
// overlay on the same tab, cannot make the old frame current again.
struct Stamp {
    captured: Instant,
    capture_time: Duration,
    binding: u64,
    config: usize,
    sources: Sources,
    native: presentation::Properties,
}

impl Stamp {
    fn matches(&self, view: &View, term: &TermWindow) -> bool {
        if view.binding_revision != self.binding
            || term.config.generation() != self.config
            || presentation::properties(&view.window).ok() != Some(self.native)
        {
            return false;
        }
        term.same_pane_layout(&self.sources)
    }

    fn covers(&self, displayed: &Sources) -> bool {
        self.sources.iter().all(|source| {
            displayed
                .iter()
                .all(|prior| !source.owner.ptr_eq(&prior.owner) || source.seqno >= prior.seqno)
        })
    }
}

// Tab hits carry indices into the displayed order. Two frames can
// have identical rectangles and titles while those indices mean different tabs.
fn tab_binding(
    hit: Option<&crate::termwindow::UIItem>,
    tabs: &Arc<[mux::tab::TabId]>,
) -> Option<Arc<[mux::tab::TabId]>> {
    use crate::termwindow::UIItemType;
    match &hit?.item_type {
        UIItemType::TabBar(_) | UIItemType::CloseTab(_) => Some(Arc::clone(tabs)),
        _ => None,
    }
}

struct Pointer {
    cell: Option<PointerCell>,
    sources: Rc<Sources>,
    modal: Option<Weak<dyn crate::termwindow::modal::Modal>>,
    event: window::MouseEvent,
    hit: Option<crate::termwindow::UIItem>,
    tabs: Option<Arc<[mux::tab::TabId]>>,
    popup_member: Option<mux::tab::TabId>,
    groups: Option<Rc<crate::termwindow::tabgrouppopup::DisplayedHints>>,
    pane: PaneRef,
    dimensions: window::Dimensions,
}

enum Deferred {
    Pointer(Pointer),
    Input {
        pane: PaneRef,
        tab: Option<mux::tab::TabId>,
        input: TerminalInput,
        continuation: bool,
    },
}

enum TerminalInput {
    Key(window::KeyEvent, Key, Option<String>),
    Shortcut(
        config::lua::ActionOwner,
        Box<config::keyassignment::KeyAssignment>,
    ),
    Paste(String),
    SendKey(termwiz::input::KeyCode, window::Modifiers),
}

struct Queued {
    since: Instant,
    binding: u64,
    action: Deferred,
    _input: wezterm_client::pane::InputOperation<'static>,
}

struct View {
    window: Window,
    term: Weak<RefCell<TermWindow>>,
    binding: usize,
    binding_revision: u64,
    latest: Rc<Sources>,
    layer: Option<Arc<Layer>>,
    dirty: bool,
    waiting_since: Option<Instant>,
    displayed_modal: Option<Weak<dyn crate::termwindow::modal::Modal>>,
    displayed: Option<Image>,
    needs_visible_frame: bool,
    input: Vec<Queued>,
    last_press: Option<(u64, PaneRef, Option<mux::tab::TabId>)>,
    text_bytes: usize,
}

struct Attempt {
    id: u64,
    deadline: Instant,
    worker: Worker,
    client: SyncWeak<ClientInner>,
    epoch: u64,
    input: Option<(u64, u64)>,
    reason: &'static str,
}

struct LeaveFullscreen {
    generation: u64,
    deadline: Instant,
    // A view id is never reused. A rebind also invalidates the request.
    views: Vec<(u64, u64)>,
}

struct Submission {
    generation: u64,
    deadline: Instant,
    _images: Vec<Image>,
    _worker: Option<Worker>,
}

struct WindowHost {
    endpoint: Endpoint,
    domain: String,
    instance: u64,
    executable: PathBuf,
    monitor: InputMonitor,
    views: BTreeMap<u64, View>,
    next_view: u64,
    next_generation: u64,
    next_frame: u64,
    next_request: u64,
    active: Option<Worker>,
    active_request: Option<u64>,
    submission: Option<Submission>,
    pending: Option<Attempt>,
    result: Option<Outcome>,
    fullscreen: Option<Fullscreen>,
    leaving: Option<LeaveFullscreen>,
    activated_at_ms: Option<u64>,
}

pub(crate) fn initialize(domain: &str) -> anyhow::Result<()> {
    // Save the original launch path before any bundle replacement. Rechecking
    // current_exe later can instead follow the process into its backup bundle.
    let executable = std::env::current_exe()?.canonicalize()?;
    let instance = fastrand::u64(1..);
    let host = WindowHost {
        endpoint: Endpoint::open(Report::new(instance, domain, installation(&executable)))?,
        domain: domain.to_owned(),
        instance,
        executable,
        monitor: InputMonitor::new()?,
        views: BTreeMap::new(),
        next_view: 0,
        next_generation: 0,
        next_frame: 0,
        next_request: 1,
        active: None,
        active_request: None,
        submission: None,
        pending: None,
        result: None,
        fullscreen: None,
        leaving: None,
        activated_at_ms: None,
    };
    HOST.with(|slot| {
        slot.replace(Some(host));
    });
    Ok(())
}

// The connection dialog can register the only window before the client exists.
pub(crate) fn publish_attachment() {
    operate(|host| host.publish());
}

pub(crate) fn register(window: &Window, term: &Rc<RefCell<TermWindow>>) {
    operate(|host| {
        host.next_view += 1;
        let binding = term.borrow().mux_window_id;
        host.views.insert(
            host.next_view,
            View {
                window: window.clone(),
                term: Rc::downgrade(term),
                binding,
                binding_revision: 0,
                latest: Rc::default(),
                layer: None,
                dirty: true,
                waiting_since: None,
                displayed_modal: None,
                displayed: None,
                needs_visible_frame: false,
                input: Vec::new(),
                last_press: None,
                text_bytes: 0,
            },
        );
    })
}

pub(crate) fn forget(window: &Window) {
    let _ = HOST.try_with(|slot| {
        if let Ok(mut owner) = slot.try_borrow_mut() {
            if let Some(host) = owner.as_mut() {
                host.views.retain(|_, view| &view.window != window);
                host.publish();
            }
        }
    });
}

/// The embedded renderer serves the window until the first successful switch.
pub(crate) fn redraw(window: &Window) -> bool {
    let mut delegated = false;
    operate(|host| {
        if let Some(view) = host.views.values_mut().find(|v| v.window == *window) {
            view.dirty = true;
            delegated = host.active.is_some();
            if delegated {
                defer_drive();
            }
        }
    });
    delegated
}

fn same_modal<M: ?Sized>(before: &Option<Weak<M>>, now: Option<&Rc<M>>) -> bool {
    match (before, now) {
        (None, None) => true,
        (Some(before), Some(now)) => before.ptr_eq(&Rc::downgrade(now)),
        _ => false,
    }
}

pub(crate) fn dispatching_input() -> bool {
    DISPATCHING_INPUT.get()
}

struct InputDispatch(bool);

impl InputDispatch {
    fn enter() -> Self {
        Self(DISPATCHING_INPUT.replace(true))
    }
}

impl Drop for InputDispatch {
    fn drop(&mut self) {
        DISPATCHING_INPUT.set(self.0);
    }
}

// Drain a batch without yielding. A shortcut that opens an overlay or
// changes tabs determines the recipient of the next input in this batch.
// A focus change outside the batch cannot redirect an earlier write.
fn deliver_inputs(
    binding: u64,
    actions: impl IntoIterator<Item = Queued>,
    term: &mut TermWindow,
    window: &Window,
) {
    fn changed_recipient(term: &TermWindow, target: &Arc<dyn mux::pane::Pane>) -> bool {
        term.get_modal().is_some()
            || term
                .get_active_pane_or_overlay()
                .is_none_or(|active| !Arc::ptr_eq(target, &active))
    }

    let _dispatch = InputDispatch::enter();
    let mut follow_action = false;
    let mut press_after_action = false;
    let mut command_target = None;
    for queued in actions {
        if queued.binding != binding {
            log::warn!("The original window of a pending input is no longer available");
            continue;
        }
        match queued.action {
            Deferred::Pointer(action) => {
                if matches!(action.event.kind, window::MouseEventKind::Press(_)) {
                    press_after_action = follow_action;
                }
                action.deliver(term, window);
            }
            Deferred::Input {
                pane,
                tab,
                input,
                continuation,
            } => {
                if !continuation {
                    if press_after_action {
                        // A shortcut may have opened a search or switched tabs.
                        // It cannot redirect a new press whose own split moved
                        // or disappeared before the batch was delivered.
                        follow_action = pane
                            .upgrade()
                            .is_some_and(|owner| term.owns_input_target(&owner, tab));
                        press_after_action = false;
                    }
                    let active = term.get_active_pane_or_overlay();
                    let target = if follow_action {
                        active.clone()
                    } else {
                        pane.upgrade()
                    };
                    // Just as in synchronous dispatch, changing tabs in Multiple
                    // only redirects the next independent command.
                    command_target = target.map(|target| {
                        let focused = active.as_ref().is_some_and(|p| Arc::ptr_eq(p, &target));
                        // A previous command may already have switched tabs.
                        // Remember the tab of the resolved pane, not the press.
                        let owner_tab = if follow_action {
                            term.input_target_tab(&target)
                        } else {
                            tab
                        };
                        (target, focused, owner_tab)
                    });
                }
                let Some((target, focused, owner_tab)) = command_target.as_ref() else {
                    log::warn!("The target of a pending key is no longer attached");
                    continue;
                };
                // A preceding command can leave a removed split active
                // until the next layout pass. Check independent keys too.
                if !term.owns_input_target(target, *owner_tab) {
                    log::warn!("The original pane of a pending command is no longer attached here");
                    continue;
                }
                match input {
                    TerminalInput::Key(event, key, table) => {
                        // A click may focus another overlay, or a command
                        // may change bindings without replacing the pane.
                        // Recheck the unbound key in its actual recipient.
                        if *focused
                            && (term.get_modal().is_some()
                                || target
                                    .downcast_ref::<crate::overlay::CopyOverlay>()
                                    .is_some())
                            && (follow_action || term.current_key_table_name() != table)
                        {
                            term.dispatch_key_event(event, window, Some(key));
                            follow_action = follow_action || changed_recipient(term, target);
                        } else {
                            term.send_terminal_key(Arc::clone(target), window, event, key)
                        }
                    }
                    TerminalInput::Shortcut(owner, action) => {
                        if !*focused
                            && !matches!(
                                *action,
                                config::keyassignment::KeyAssignment::SendString(_)
                                    | config::keyassignment::KeyAssignment::EmitEvent(_)
                            )
                        {
                            log::warn!(
                                "The original split for a pending shortcut is no longer active"
                            );
                            continue;
                        }
                        if term.perform_from(&owner, target, &action).is_err() {
                            log::warn!("The pending shortcut could not be delivered");
                        }
                        follow_action =
                            *focused && (follow_action || changed_recipient(term, target));
                    }
                    TerminalInput::SendKey(key, mods) => {
                        if target.key_down(key, mods).is_err() {
                            log::warn!("The pending key could not be delivered");
                        }
                    }
                    TerminalInput::Paste(text) => {
                        if target.send_paste(&text).is_ok() {
                            term.maybe_scroll_to_bottom_for_input(target);
                        }
                    }
                }
            }
        }
    }
    // A deferred shortcut can change the keyboard recipient outside
    // the dispatch of the original window event.
    term.update_password_input(window);
}

impl Pointer {
    fn source(&self) -> Option<&crate::termwindow::scene::RenderingSource> {
        let cell = self.cell?;
        self.sources.iter().find(|s| s.contains(cell))
    }

    fn deliver(self, term: &mut TermWindow, window: &Window) {
        // Identical coordinates and row numbers do not identify a panel.
        if self.dimensions == term.dimensions
            && term.accepts_pointer(&self.sources, &self.event, Some(&self.pane))
            && same_modal(&self.modal, term.get_modal().as_ref())
            && self.hit == term.resolve_ui_item(&self.event)
            && self.tabs == tab_binding(self.hit.as_ref(), &term.displayed_tab_ids)
            && self.popup_member == term.popup_hit(self.hit.as_ref())
            && self.groups == term.group_hit(self.hit.as_ref())
            && self
                .cell
                .is_none_or(|cell| term.pointer_cell(&self.event, None) == Some(cell))
        {
            if let Some(cell) = self.cell {
                let Some(source) = self.source() else {
                    term.discard_pointer(&self.event);
                    return;
                };
                if !source.still_shown(term, cell) {
                    // The displayed split is still here, but a link or row
                    // behind the click changed. Only its focus is still valid.
                    // A press beside the drawer hides it whatever is under it.
                    if let window::MouseEventKind::Press(press) = &self.event.kind {
                        let on = self.hit.as_ref().map(|item| &item.item_type);
                        if term.dismiss_command_drawer(*press, self.event.coords.x, on) {
                            return;
                        }
                        term.focus_pointer_split(cell.index);
                        window.invalidate();
                    }
                    term.discard_pointer(&self.event);
                    return;
                }
            }
            term.deliver_mouse_event(self.event, window);
        } else {
            term.discard_pointer(&self.event);
        }
    }
}

// Account for composed text separately from the fixed-size input records.
// Keep the entire queue within one scene's byte budget.
fn can_queue<T>(pending: &mut Vec<T>, bytes: usize) -> bool {
    let limit = bytes / std::mem::size_of::<T>().max(1);
    let n = pending.len();
    n < limit
        && (n < pending.capacity() || pending.try_reserve_exact((limit - n).min(n.max(1))).is_ok())
}

/// During a group presentation use the installed map only after native
/// completion. A previously hidden view also needs a fresh visible frame.
pub(crate) fn defer_pointer(
    window: &Window,
    term: &mut TermWindow,
    event: &window::MouseEvent,
) -> bool {
    let mut waiting = false;
    let mut recover = None;
    operate(|host| {
        let Some(generation) = host.active.as_ref().map(|worker| worker.generation) else {
            return;
        };
        let Some(view) = host.views.values_mut().find(|v| v.window == *window) else {
            return;
        };
        let pending =
            host.submission.is_some() || view.needs_visible_frame || !view.input.is_empty();
        let hit = term.resolve_ui_item(event);
        let cell = if hit.is_none()
            && term.get_modal().is_none()
            && matches!(
                event.kind,
                window::MouseEventKind::Press(_) | window::MouseEventKind::Release(_)
            ) {
            term.pointer_cell(event, view.pending_press())
        } else {
            None
        };
        // Pending input checks the captured cell at delivery. An immediate
        // click also cannot follow a new link behind the displayed one.
        if !same_modal(&view.displayed_modal, term.get_modal().as_ref())
            || !term.accepts_pointer(&view.latest, event, None)
            || (!pending
                && cell.is_some_and(|cell| {
                    !view
                        .latest
                        .iter()
                        .any(|s| s.contains(cell) && s.still_shown(term, cell))
                }))
        {
            term.discard_pointer(event);
            view.dirty = true;
            waiting = true;
            defer_drive();
            return;
        }
        if !pending {
            return;
        }
        let Some(pane) = term.get_active_pane_or_overlay() else {
            return;
        };
        let tabs = tab_binding(hit.as_ref(), &term.displayed_tab_ids);
        let action = Pointer {
            cell,
            sources: Rc::clone(&view.latest),
            modal: term.get_modal().as_ref().map(Rc::downgrade),
            event: event.clone(),
            popup_member: term.popup_hit(hit.as_ref()),
            groups: term.group_hit(hit.as_ref()),
            hit,
            tabs,
            pane: view
                .pending_press()
                .cloned()
                .unwrap_or_else(|| Arc::downgrade(&pane)),
            dimensions: term.dimensions,
        };
        waiting = true;
        if view.input.is_empty() && host.submission.is_none() {
            tick(generation);
        }
        if let Err(queue) = view.push(term, Deferred::Pointer(action), 0) {
            recover = Some(queue);
            host.failed(generation, "input queue full");
            return;
        }
        view.dirty = true;
        defer_drive();
    });
    if let Some((binding, queue, last)) = recover {
        deliver_inputs(
            binding,
            queue.into_iter().chain(std::iter::once(last)),
            term,
            window,
        );
    }
    waiting
}

/// Raw keys, bindings and modal edits resolve synchronously. A press
/// that selects a split precedes its resulting input and commands.
pub(crate) fn defer_key(term: &mut TermWindow, event: &window::KeyEvent, key: &Key) -> bool {
    defer_input(term, None, |term, _| {
        let text = |key: &window::KeyCode| match key {
            window::KeyCode::Composed(s) => s.len(),
            _ => 0,
        };
        let table = term.current_key_table_name();
        let bytes = text(&event.key)
            + table.as_ref().map_or(0, String::len)
            + event.raw.as_ref().map_or(0, |r| text(&r.key))
            + match key {
                Key::Composed(s) => s.len(),
                _ => 0,
            };
        Some((TerminalInput::Key(event.clone(), key.clone(), table), bytes))
    })
}

// Lookup and key-table changes must finish before Cocoa dispatches the
// next key. Multiple expands through the same dispatcher one action at a time.
fn needs_ordered_delivery(action: &config::keyassignment::KeyAssignment) -> bool {
    use config::keyassignment::KeyAssignment::*;
    !matches!(
        action,
        Multiple(_)
            | ActivateKeyTable { .. }
            | PopKeyTable
            | ClearKeyTableStack
            | Nop
            | DisableDefaultAssignment
    )
}

// Account for the variable-size fields in a queued command, including
// nested dialog actions. This runs only behind a pending terminal press.
fn payload_bytes(value: &wezterm_dynamic::Value) -> usize {
    use wezterm_dynamic::Value::*;
    let nested = match value {
        String(s) => s.len(),
        Array(items) => items.iter().map(payload_bytes).sum(),
        Object(fields) => fields
            .iter()
            .map(|(key, value)| payload_bytes(key) + payload_bytes(value))
            .sum(),
        _ => 0,
    };
    std::mem::size_of_val(value) + nested
}

pub(crate) fn defer_shortcut(
    term: &mut TermWindow,
    action: &config::keyassignment::KeyAssignment,
    queued: &mut bool,
) -> bool {
    use config::keyassignment::{ClipboardPasteSource, KeyAssignment::*};
    use futures::FutureExt;
    use wezterm_dynamic::ToDynamic;
    if !needs_ordered_delivery(action) {
        return false;
    }
    defer_input(term, Some(queued), |term, window| {
        // The macOS window returns an immediate pasteboard read. Bind its
        // contents to the shortcut now, before any later clipboard change.
        if let PasteFrom(clipboard) = action {
            let kind = match clipboard {
                ClipboardPasteSource::Clipboard => window::Clipboard::Clipboard,
                ClipboardPasteSource::PrimarySelection => window::Clipboard::PrimarySelection,
            };
            let Some(Ok(text)) = window.get_clipboard(kind).now_or_never() else {
                log::warn!("Cannot read the clipboard for the pending shortcut");
                return None;
            };
            let bytes = text.len();
            return Some((TerminalInput::Paste(text), bytes));
        }
        let bytes = match action {
            SendString(s) => s.len(),
            EmitEvent(event) => event.name.len(),
            SendKey(k) => {
                let Key::Code(key) = term.win_key_code_to_termwiz_key_code(
                    &k.key.resolve(term.config.key_map_preference),
                ) else {
                    return None;
                };
                return Some((TerminalInput::SendKey(key, k.mods), 0));
            }
            _ => payload_bytes(&action.to_dynamic()),
        };
        Some((
            TerminalInput::Shortcut(term.action_owner().clone(), Box::new(action.clone())),
            bytes + std::mem::size_of_val(action),
        ))
    })
}

fn defer_input(
    term: &mut TermWindow,
    shortcut: Option<&mut bool>,
    resolve: impl FnOnce(&mut TermWindow, &Window) -> Option<(TerminalInput, usize)>,
) -> bool {
    let Some(window) = term.window.clone() else {
        return false;
    };
    if term.get_modal().is_some() {
        return false;
    }
    let mut waiting = false;
    let mut recover = None;
    operate(|host| {
        let Some(generation) = host.active.as_ref().map(|w| w.generation) else {
            return;
        };
        let Some(view) = host.views.values_mut().find(|v| v.window == window) else {
            return;
        };
        let Some((pressed, tab)) = view.press_target() else {
            return;
        };
        waiting = true;
        let Some((input, bytes)) = resolve(term, &window) else {
            return;
        };
        let pane = pressed.clone();
        let continuation = shortcut.is_some_and(|queued| std::mem::replace(queued, true));
        let action = Deferred::Input {
            pane,
            tab,
            input,
            continuation,
        };
        if let Err(queue) = view.push(term, action, bytes) {
            recover = Some(queue);
            host.failed(generation, "input queue full");
        }
    });
    if let Some((binding, queue, last)) = recover {
        deliver_inputs(
            binding,
            queue.into_iter().chain(std::iter::once(last)),
            term,
            &window,
        );
    }
    waiting
}

impl View {
    fn pending_press(&self) -> Option<&PaneRef> {
        self.press_target().map(|(owner, _)| owner)
    }

    fn press_target(&self) -> Option<(&PaneRef, Option<mux::tab::TabId>)> {
        let (binding, owner, tab) = self.last_press.as_ref()?;
        (*binding == self.binding_revision).then_some((owner, *tab))
    }

    fn take_input(&mut self) -> Vec<Queued> {
        self.last_press = None;
        self.text_bytes = 0;
        std::mem::take(&mut self.input)
    }

    fn push(
        &mut self,
        term: &TermWindow,
        action: Deferred,
        bytes: usize,
    ) -> Result<(), (u64, Vec<Queued>, Queued)> {
        let entry = Queued {
            since: Instant::now(),
            binding: self.binding_revision,
            action,
            _input: wezterm_client::pane::begin_input(),
        };
        let used = self.text_bytes.saturating_add(bytes);
        if !can_queue(
            &mut self.input,
            crate::engine_protocol::BODY_BYTES.saturating_sub(used),
        ) {
            // The caller already borrows the TermWindow. It will drain these
            // after switching to the live embedded renderer.
            return Err((self.binding_revision, self.take_input(), entry));
        }
        if let Deferred::Pointer(click) = &entry.action {
            // Typing after a press goes to the split it selected. A press on
            // the strip selects none.
            let on_strip = click
                .source()
                .is_some_and(|source| term.is_strip_pane(&source.owner));
            if matches!(click.event.kind, window::MouseEventKind::Press(_)) && !on_strip {
                // Resync can remove a split from the tab before its pane
                // leaves the registry. Keep the tab that owned the press.
                self.last_press = click.source().map(|source| {
                    let tab = source
                        .owner
                        .upgrade()
                        .and_then(|target| term.input_target_tab(&target));
                    (entry.binding, source.owner.clone(), tab)
                });
            }
        }
        self.input.push(entry);
        self.text_bytes = used;
        Ok(())
    }

    fn deliver_input(&mut self) {
        if self.needs_visible_frame || self.input.is_empty() {
            return;
        }
        let Some(holder) = self.term.upgrade() else {
            return;
        };
        let Ok(mut term) = holder.try_borrow_mut() else {
            return;
        };
        deliver_inputs(
            self.binding_revision,
            self.take_input(),
            &mut term,
            &self.window,
        );
    }
}

pub(crate) fn rebind(window: &Window, binding: usize) {
    operate(|host| {
        if let Some(v) = host.views.values_mut().find(|v| v.window == *window) {
            v.binding = binding;
            v.binding_revision += 1;
            v.latest = Rc::default();
            v.dirty = true;
        }
    });
}

pub(crate) fn painted_directly(term: &TermWindow) {
    operate(|host| {
        if host.pending.is_some() {
            if let Some(v) = host
                .views
                .values_mut()
                .find(|v| v.binding == term.mux_window_id)
            {
                v.latest = Rc::new(term.rendering_sources());
            }
        }
    })
}

fn defer_drive() {
    if DRIVE_QUEUED.with(|q| q.replace(true)) {
        return;
    }
    promise::spawn::spawn_into_main_thread(async {
        DRIVE_QUEUED.with(|q| q.set(false));
        operate(|h| h.drive());
    })
    .detach();
}

fn tick(generation: u64) {
    if !RUNNING_TICKS.with(|set| set.borrow_mut().insert(generation)) {
        return;
    }
    promise::spawn::spawn(async move {
        loop {
            let fps = config::configuration().max_fps.max(1);
            smol::Timer::after(Duration::from_secs_f64(1. / fps as f64)).await;
            let mut again = false;
            operate(|h| {
                if h.needs_tick(generation) {
                    h.drive();
                    again = h.needs_tick(generation);
                }
            });
            if !again {
                RUNNING_TICKS.with(|set| set.borrow_mut().remove(&generation));
                break;
            }
        }
    })
    .detach();
}

fn full_set(expected: impl Iterator<Item = u64>, received: impl Iterator<Item = u64>) -> bool {
    let mut missing: BTreeSet<_> = expected.collect();
    if missing.is_empty() {
        return false;
    }
    for id in received {
        if !missing.remove(&id) {
            return false;
        }
    }
    missing.is_empty()
}

impl WindowHost {
    // Keep snapshot publication off the hot path when only pixels change.
    fn state(&self) -> (usize, u64, u64, Option<u64>, Outcome, Option<Fullscreen>) {
        (
            self.views.len(),
            self.next_view,
            self.next_request,
            self.active.as_ref().map(|w| w.generation),
            self.last_result(),
            self.fullscreen,
        )
    }

    fn last_result(&self) -> Outcome {
        self.pending_result(self.next_request - 1)
            .unwrap_or(Outcome::SERVING)
    }

    fn publish(&self) {
        let client = self
            .attachment()
            .map(|c| Arc::downgrade(&c))
            .unwrap_or_default();
        self.endpoint
            .publish(self.report(self.last_result()), client);
    }

    fn report(&self, result: Outcome) -> Report {
        let worker = self.active.as_ref();
        Report {
            host_pid: std::process::id(),
            instance: self.instance,
            epoch: self
                .attachment()
                .and_then(|client| client.client.connection_epoch()),
            next_request: self.next_request,
            domain: self.domain.clone(),
            host_build: wezterm_version::wezterm_version(),
            installation: installation(&self.executable),
            host_fingerprint: host_fingerprint(),
            engine_build: worker
                .and_then(|w| w.build.as_ref())
                .map(|b| b.build.clone())
                .unwrap_or_else(|| wezterm_version::wezterm_version().to_owned()),
            engine_fingerprint: worker
                .and_then(|w| w.build.as_ref())
                .map(|b| b.engine_fingerprint.clone())
                .unwrap_or_else(|| ENGINE_FINGERPRINT.to_owned()),
            generation: worker.map_or(0, |w| w.generation),
            activated_at_ms: self.activated_at_ms,
            fullscreen: if result.request != 0
                && self.result.is_some_and(|r| r.request == result.request)
            {
                self.fullscreen
            } else {
                None
            },
            renderer_pid: worker.and_then(|w| w.pid),
            views: self.views.len(),
            retirement_safe: None,
            retirement_blocker: None,
            retirement_held: None,
            result,
        }
    }

    fn pending_result(&self, request: u64) -> Option<Outcome> {
        if let Some(p) = self.pending.as_ref().filter(|p| p.id == request) {
            return Some(Outcome {
                request,
                status: if p.worker.busy() {
                    Status::Staging
                } else {
                    Status::Waiting
                },
                reason: p.reason,
            });
        }
        self.result.filter(|r| r.request == request)
    }

    fn update(
        &mut self,
        instance: u64,
        request: u64,
        epoch: u64,
        received: Instant,
        timeout: Duration,
        expected: Option<[u8; 32]>,
        leave_fullscreen: bool,
    ) -> Report {
        let unknown = Outcome::unknown(request);
        if instance != self.instance || request == 0 {
            return self.report(unknown);
        }
        if let Some(result) = self.pending_result(request) {
            return self.report(result);
        }
        if self.pending.is_some() || self.submission.is_some() || self.leaving.is_some() {
            return self.report(Outcome {
                request,
                status: Status::Busy,
                reason: "another update is running",
            });
        }
        if request != self.next_request {
            return self.report(unknown);
        }
        self.next_request += 1;
        let result = match self.start(request, epoch, received, timeout, expected) {
            Ok(()) => Outcome {
                request,
                status: Status::Waiting,
                reason: "starting renderer",
            },
            Err(reason) => Outcome {
                request,
                status: Status::AbortedOldRetained,
                reason,
            },
        };
        self.fullscreen =
            (leave_fullscreen && self.pending.is_some()).then_some(Fullscreen::Pending);
        self.result = Some(result);
        self.report(result)
    }

    fn attachment(&self) -> Option<Arc<ClientInner>> {
        let domain = mux::Mux::try_get()?.get_domain_by_name(&self.domain)?;
        if domain.state() != mux::domain::DomainState::Attached {
            return None;
        }
        ClientDomain::get_client_inner_for_domain(domain.domain_id()).ok()
    }

    fn start(
        &mut self,
        id: u64,
        epoch: u64,
        received: Instant,
        timeout: Duration,
        expected: Option<[u8; 32]>,
    ) -> Result<(), &'static str> {
        let deadline = received.checked_add(timeout).ok_or("invalid timeout")?;
        let timeout = deadline.saturating_duration_since(Instant::now());
        if timeout.is_zero() || self.views.is_empty() {
            return Err("no window or time remaining");
        }
        let inner = self.attachment().ok_or("attachment unavailable")?;
        if inner.client.connection_epoch() != Some(epoch) {
            return Err("attachment changed");
        }
        self.check_ownership(&inner)?;
        let client = Arc::downgrade(&inner);
        self.next_generation += 1;
        let generation = self.next_generation;
        let worker = Worker::start(generation, self.executable.clone(), timeout, expected)
            .map_err(|_| "cannot start renderer")?;
        self.pending = Some(Attempt {
            id,
            deadline,
            worker,
            client,
            epoch,
            input: None,
            reason: "preparing renderer",
        });
        tick(generation);
        Ok(())
    }

    fn inspect_for_retirement(&self) -> Report {
        let mut report = self.report(Outcome::SERVING);
        report.retirement_blocker = if report.epoch.is_none() {
            Some(Blocker::of("attachment unavailable"))
        } else {
            self.retirement_blocker()
        };
        report.retirement_safe = Some(report.retirement_blocker.is_none());
        report
    }

    fn retirement_blocker(&self) -> Option<Blocker> {
        if self.pending.is_some() || self.submission.is_some() {
            return Some(Blocker::of("renderer update in progress"));
        }
        if let Err(reason) = self.boundary() {
            return Some(Blocker::of(reason));
        }
        self.views.values().find_map(|view| {
            let term = view.term.upgrade();
            let Some(term) = term.as_ref().and_then(|term| term.try_borrow().ok()) else {
                return Some(Blocker::of("window closed or in use"));
            };
            let (reason, pane) = term.command_to_lose()?;
            Some(Blocker {
                tty: pane.tty_name(),
                ..Blocker::of(reason)
            })
        })
    }

    fn boundary(&self) -> Result<(u64, u64), &'static str> {
        let owner = self.attachment().ok_or("attachment unavailable")?;
        self.check_ownership(&owner)?;
        let native = self.monitor.idle_revision()?;
        let async_input =
            wezterm_client::pane::completed_input_revision().ok_or("pending terminal input")?;
        let fe = crate::frontend::try_front_end().ok_or("GUI unavailable")?;
        let gui = fe.gui_windows();
        if self.views.is_empty() || fe.is_switching_workspace() || gui.len() != self.views.len() {
            return Err("workspace membership changed");
        }
        // A command overlay is intentionally not a tab. Identify every
        // local PTY by the exact pane a retained window owns, even hidden.
        let mux = mux::Mux::try_get().ok_or("mux unavailable")?;
        let mut commands = mux
            .iter_panes()
            .into_iter()
            .filter(|p| p.downcast_ref::<mux::localpane::LocalPane>().is_some())
            .collect::<Vec<_>>();
        for v in self.views.values() {
            if !gui
                .iter()
                .any(|g| g.window == v.window && g.mux_window_id == v.binding)
            {
                return Err("view binding changed");
            }
            let holder = v.term.upgrade().ok_or("window closed")?;
            let term = holder.try_borrow().map_err(|_| "event handler running")?;
            if !v.window.input_is_settled() {
                return Err("native composition or live resize");
            }
            if !term.input_settled() {
                return Err("window input in progress");
            }
            if term.mux_window_id != v.binding {
                return Err("window binding changed");
            }
            for owned in term.resident_commands()? {
                let index = commands
                    .iter()
                    .position(|p| Arc::ptr_eq(p, owned))
                    .ok_or("local command changed")?;
                commands.swap_remove(index);
            }
        }
        if !commands.is_empty() {
            return Err("unbound local command");
        }
        Ok((native, async_input))
    }

    fn abort(&mut self, reason: &'static str) {
        if let Some(p) = self.pending.take() {
            self.fullscreen = None;
            self.result = Some(Outcome {
                request: p.id,
                status: Status::AbortedOldRetained,
                reason,
            });
        }
    }

    fn check_ownership(&self, owner: &ClientInner) -> Result<(), &'static str> {
        let mux = mux::Mux::try_get().ok_or("mux unavailable")?;
        for id in mux.iter_windows() {
            let window = mux.get_window(id).ok_or("mux window closed")?;
            for tab in window.iter_tabs() {
                for position in tab.iter_panes_ignoring_zoom() {
                    if position.pane.domain_id() != owner.local_domain_id {
                        return Err("multiple connections in this window host");
                    }
                }
            }
        }
        Ok(())
    }

    fn attachment_matches(&self, pending: &Attempt) -> bool {
        self.attachment().is_some_and(|a| {
            SyncWeak::ptr_eq(&Arc::downgrade(&a), &pending.client)
                && a.client.connection_epoch() == Some(pending.epoch)
        })
    }

    fn record_activation(&mut self) {
        let state = self.report(Outcome::SERVING);
        self.activated_at_ms = wezterm_stats::Stats::renderer_activated(
            state.generation,
            state.host_build,
            &state.engine_build,
            &state.engine_fingerprint,
        );
    }

    fn finish_fullscreen_request(&mut self) {
        let Some(exit) = &self.leaving else {
            return;
        };
        let mut status = Fullscreen::Exited;
        for &(id, revision) in &exit.views {
            let Some(view) = self
                .views
                .get(&id)
                .filter(|v| v.binding_revision == revision)
            else {
                status = Fullscreen::Failed;
                break;
            };
            let settled = view.term.upgrade().is_some_and(|holder| {
                holder.try_borrow().is_ok_and(|term| {
                    !term.window_state.contains(window::WindowState::FULL_SCREEN)
                        && term.resizes_pending == 0
                })
            });
            if !settled {
                status = Fullscreen::Pending;
            }
        }
        if status == Fullscreen::Pending && Instant::now() >= exit.deadline {
            status = Fullscreen::Failed;
        }
        if status != Fullscreen::Pending {
            self.fullscreen = Some(status);
            self.leaving = None;
        }
    }

    fn needs_tick(&self, generation: u64) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|p| p.worker.generation == generation)
            || self
                .submission
                .as_ref()
                .is_some_and(|s| s.generation == generation)
            || self
                .leaving
                .as_ref()
                .is_some_and(|exit| exit.generation == generation)
            || self.active.as_ref().is_some_and(|w| {
                w.generation == generation
                    && (w.busy()
                        || self
                            .views
                            .values()
                            .any(|v| !v.input.is_empty() || v.waiting_since.is_some()))
            })
    }

    fn drive(&mut self) {
        if self.submission.is_none() {
            self.finish_fullscreen_request();
        }
        if let Some(s) = &self.submission {
            if Instant::now() >= s.deadline {
                self.failed(s.generation, "presentation acknowledgement missing");
            } else {
                return;
            }
        }
        self.views.retain(|_, v| v.term.strong_count() != 0);
        // An occluded view can be reactivated while rows are still
        // missing, before any render request has started its I/O timeout.
        if let Some(active) = &self.active {
            if active.expired()
                || self.views.values().any(|v| {
                    v.waiting_since
                        .is_some_and(|at| at.elapsed() >= worker::FRAME_TIMEOUT)
                        || v.input
                            .first()
                            .is_some_and(|p| p.since.elapsed() >= worker::FRAME_TIMEOUT)
                })
            {
                self.failed(active.generation, "unable to produce a visible frame");
            }
        }
        for v in self.views.values_mut() {
            if let Some(t) = v.term.upgrade() {
                if let Ok(t) = t.try_borrow() {
                    if v.binding != t.mux_window_id {
                        v.binding = t.mux_window_id;
                        v.binding_revision += 1;
                        v.latest = Rc::default();
                        v.dirty = true;
                    }
                }
            }
        }
        if let Some(p) = &self.pending {
            if Instant::now() >= p.deadline {
                self.abort(p.reason);
            } else if !self.attachment_matches(p) {
                self.abort("attachment changed");
            } else if self.views.is_empty() {
                self.abort("all views closed");
            }
        }
        if let Some(p) = &self.pending {
            if p.worker.pid.is_some() && !p.worker.busy() {
                match self.boundary() {
                    Ok(input) => {
                        let gen = p.worker.generation;
                        match self.collect(gen, true) {
                            Ok(batch) => {
                                let pending = self.pending.as_mut().unwrap();
                                pending.input = Some(input);
                                pending.reason = "waiting for a complete set of images";
                                if pending
                                    .worker
                                    .send(batch, self.views.keys().copied().collect())
                                    .is_err()
                                {
                                    self.abort("renderer unavailable");
                                }
                            }
                            Err(_) => {
                                self.pending.as_mut().unwrap().reason =
                                    "incomplete visible rows or window layout"
                            }
                        }
                    }
                    Err(reason) => self.pending.as_mut().unwrap().reason = reason,
                }
            }
        }
        if let Some(worker) = &self.active {
            if !worker.busy() && worker.pid.is_some() && self.views.values().any(|v| v.dirty) {
                let generation = worker.generation;
                let ready = self.collect(generation, false);
                // A missing row may never produce another invalidation.
                // Retry at frame cadence and bound the wait by the same
                // deadline as an in-flight renderer operation.
                for view in self.views.values_mut().filter(|v| v.dirty) {
                    if view.waiting_since.is_none() {
                        view.waiting_since = Some(Instant::now());
                        tick(generation);
                    }
                }
                if let Ok(batch) = ready {
                    if !batch.is_empty() {
                        let worker = self.active.as_mut().unwrap();
                        if worker
                            .send(batch, self.views.keys().copied().collect())
                            .is_err()
                        {
                            self.failed(generation, "active renderer unavailable");
                        } else {
                            // This deadline follows the batch through the GPU copy
                            // even if every source view becomes clean or closes.
                            tick(generation);
                        }
                    }
                }
            }
        }
    }

    fn collect(&mut self, generation: u64, staging: bool) -> anyhow::Result<Vec<Work>> {
        let images = if staging {
            ImageRequirement::Complete
        } else {
            ImageRequirement::Available
        };
        let mut jobs = Vec::new();
        for (&view, v) in &mut self.views {
            if !staging && !v.dirty {
                continue;
            }
            let Some(t) = v.term.upgrade() else {
                bail!("view closed")
            };
            let mut term = t.try_borrow_mut()?;
            let captured = Instant::now();
            let (scene, sources) = match term.capture_scene(images) {
                Ok(captured) => captured,
                Err(e) if staging => return Err(e),
                Err(_) => continue,
            };
            self.next_frame += 1;
            let ticket = FrameTicket {
                generation,
                view,
                serial: self.next_frame,
                extent: scene.extent,
            };
            if !v
                .layer
                .as_ref()
                .is_some_and(|layer| layer.matches(&v.window))
            {
                v.layer = Some(Arc::new(Layer::new(&v.window)?));
            }
            let layer = v.layer.as_ref().unwrap().clone();
            let stamp = Stamp {
                captured,
                capture_time: captured.elapsed(),
                binding: v.binding_revision,
                config: term.config.generation(),
                sources,
                native: presentation::properties(&v.window)?,
            };
            jobs.push(Work {
                ticket,
                scene,
                layer,
                stamp,
            });
        }
        if !staging {
            for job in &jobs {
                self.views.get_mut(&job.ticket.view).unwrap().dirty = false;
            }
        }
        Ok(jobs)
    }

    fn failed(&mut self, generation: u64, reason: &'static str) {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.worker.generation == generation)
        {
            self.abort(reason);
        } else if self
            .active
            .as_ref()
            .is_some_and(|w| w.generation == generation)
        {
            self.active.take();
            self.submission.take();
            self.record_activation();
            let retired = self.active_request.take();
            if let Some(result) = self.result.as_mut().filter(|r| Some(r.request) == retired) {
                self.leaving = None;
                if self.fullscreen == Some(Fullscreen::Pending) {
                    self.fullscreen = Some(Fullscreen::Failed);
                }
                if result.status == Status::Submitted {
                    result.status = Status::CommitIncomplete;
                    result.reason = reason;
                }
            }
            for view in self.views.values_mut() {
                // The embedded renderer and all of its input owners are
                // still live. Repaint from them, never replay an operation.
                presentation::use_embedded_renderer(&view.window);
                view.latest = Rc::default();
                view.layer.take();
                view.needs_visible_frame = false;
                view.waiting_since = None;
                view.displayed_modal = None;
                view.deliver_input();
                view.window.invalidate();
            }
        }
    }

    fn presented(&mut self, generation: u64) {
        if self
            .submission
            .as_ref()
            .is_none_or(|s| s.generation != generation)
        {
            return;
        }
        if !self
            .active
            .as_ref()
            .is_some_and(|w| w.generation == generation && w.connected())
        {
            self.failed(generation, "renderer lost during presentation");
            return;
        }
        self.submission.take();
        self.record_activation();
        if let Some(exit) = &self.leaving {
            if exit.views.is_empty() {
                self.leaving = None;
                self.fullscreen = Some(Fullscreen::Unchanged);
            } else {
                for &(id, revision) in &exit.views {
                    if let Some(v) = self
                        .views
                        .get(&id)
                        .filter(|v| v.binding_revision == revision)
                    {
                        v.window.leave_fullscreen();
                    }
                }
            }
        }
        for view in self.views.values_mut() {
            view.deliver_input();
        }
        if let Some(result) = self.result.as_mut() {
            result.status = Status::Committed;
            result.reason = "frame set presented";
        }
        self.drive();
    }

    fn receive(&mut self, generation: u64, event: Event) {
        let staging = self
            .pending
            .as_ref()
            .is_some_and(|p| p.worker.generation == generation);
        let worker = if staging {
            self.pending.as_mut().map(|p| &mut p.worker)
        } else {
            self.active.as_mut().filter(|w| w.generation == generation)
        };
        let Some(worker) = worker else {
            return;
        };
        match event {
            Event::Running { pid, build } => {
                worker.pid = Some(pid);
                worker.build = Some(build);
            }
            Event::Incompatible => {
                if staging {
                    self.abort("incompatible or unverified renderer");
                    if let Some(outcome) = self.result.as_mut() {
                        outcome.status = Status::ReopenRequired;
                    }
                }
            }
            Event::Failed(reason) => self.failed(generation, reason),
            Event::Complete(frames) => {
                if !worker.accepts(&frames) {
                    self.failed(generation, "unexpected completed frames");
                    return;
                }
                if staging && !worker.connected() {
                    self.failed(generation, "candidate exited before presentation");
                    return;
                }
                if staging {
                    let p = self.pending.as_ref().unwrap();
                    if Instant::now() >= p.deadline {
                        self.abort("update timed out");
                        return;
                    }
                    if !self.attachment_matches(p) {
                        self.abort("attachment changed");
                        return;
                    }
                    if self.boundary().ok() != p.input
                        || !full_set(
                            self.views.keys().copied(),
                            frames.iter().map(|f| f.ticket.view),
                        )
                    {
                        self.drive();
                        return;
                    }
                }
                // An occluded window may have no drawable. For a visible
                // window whose binding and size still match, a failed copy
                // cannot be repaired by resubmitting the same batch.
                if frames.iter().any(|frame| {
                    frame.stamp.native.visible
                        && frame.drawable.is_none()
                        && self.views.get(&frame.ticket.view).is_some_and(|v| {
                            v.term.upgrade().is_some_and(|term| {
                                term.try_borrow().is_ok_and(|term| {
                                    frame.stamp.matches(v, &term) && frame.scene.fits(&term)
                                })
                            })
                        })
                }) {
                    self.failed(generation, "failed to prepare a visible drawable");
                    return;
                }
                match self.install(frames, staging) {
                    Ok(previous) if staging => {
                        let attempt = self.pending.take().unwrap();
                        let old = self.active.replace(attempt.worker);
                        self.active_request = Some(attempt.id);
                        self.activated_at_ms = None;
                        if self.fullscreen == Some(Fullscreen::Pending) {
                            let views = self
                                .views
                                .iter()
                                .filter_map(|(&id, view)| {
                                    let full = view.term.upgrade().is_some_and(|term| {
                                        term.borrow()
                                            .window_state
                                            .contains(window::WindowState::FULL_SCREEN)
                                    });
                                    full.then_some((id, view.binding_revision))
                                })
                                .collect();
                            self.leaving = Some(LeaveFullscreen {
                                generation,
                                deadline: attempt.deadline,
                                views,
                            });
                        }
                        self.submission = Some(Submission {
                            generation,
                            deadline: attempt.deadline,
                            _images: previous,
                            _worker: old,
                        });
                        self.result = Some(Outcome {
                            request: attempt.id,
                            status: Status::Submitted,
                            reason: "waiting for native presentation",
                        });
                    }
                    Ok(_) => {
                        for view in self.views.values_mut() {
                            view.deliver_input();
                        }
                    }
                    Err(_) => {
                        for view in self.views.values_mut() {
                            view.dirty = true;
                            if !staging {
                                view.waiting_since.get_or_insert_with(Instant::now);
                            }
                        }
                        if staging {
                            self.pending.as_mut().unwrap().reason =
                                "window changed before presentation";
                        } else {
                            tick(generation);
                            return;
                        }
                    }
                }
            }
        }
        self.drive();
    }

    fn install(&mut self, frames: Vec<PreparedFrame>, staging: bool) -> anyhow::Result<Vec<Image>> {
        let holders: Vec<_> = frames
            .iter()
            .map(|f| {
                self.views
                    .get(&f.ticket.view)
                    .and_then(|v| v.term.upgrade())
                    .context("closed view")
            })
            .collect::<anyhow::Result<_>>()?;
        let mut windows = holders
            .iter()
            .map(|t| t.try_borrow_mut())
            .collect::<Result<Vec<_>, _>>()?;
        for (f, tw) in frames.iter().zip(windows.iter_mut()) {
            let view = &self.views[&f.ticket.view];
            ensure!(
                tw.mux_window_id == view.binding
                    && f.scene.fits(tw)
                    && f.stamp.matches(view, tw)
                    && (!f.stamp.native.visible || f.drawable.is_some())
                    && f.layout.matches(tw, &f.scene)
                    && (staging || f.scene.current_panel(tw)),
                "changed binding"
            );
            if staging {
                ensure!(
                    f.stamp.covers(&view.latest),
                    "image older than visible terminal data"
                );
                let (current, owners) = tw.capture_scene(ImageRequirement::Complete)?;
                ensure!(
                    f.stamp.sources.len() == owners.len()
                        && f.stamp
                            .sources
                            .iter()
                            .zip(&owners)
                            .all(|(prior, now)| prior.owner.ptr_eq(&now.owner))
                        && f.scene.same_interaction(&current),
                    "interaction changed"
                );
                // A final burst of output may have been dispatched to the
                // worker this presentation will retire. Preserve that redraw.
                if !f.scene.sequences().eq(current.sequences()) {
                    self.views.get_mut(&f.ticket.view).unwrap().dirty = true;
                }
            }
        }
        let mut previous = Vec::with_capacity(frames.len());
        let generation = if let Some(p) = self.pending.as_ref().filter(|_| staging) {
            let native = self.monitor.idle_revision().map_err(anyhow::Error::msg)?;
            let revision =
                wezterm_client::pane::completed_input_revision().context("pending input")?;
            ensure!(
                Some((native, revision)) == p.input
                    && self.attachment_matches(p)
                    && p.worker.connected()
                    && Instant::now() < p.deadline,
                "expired stage"
            );
            p.worker.generation
        } else {
            0
        };
        presentation::present(
            generation,
            frames
                .iter()
                .map(|f| (&self.views[&f.ticket.view].window, f.drawable.as_ref())),
        )?;
        if staging {
            wezterm_stats::Stats::renderer_submitted();
        }
        for (f, tw) in frames.into_iter().zip(windows.iter_mut()) {
            let view = self.views.get_mut(&f.ticket.view).unwrap();
            if let Some(image) = view.displayed.replace(f.image) {
                previous.push(image);
            }
            view.waiting_since = None;
            view.displayed_modal = tw.get_modal().as_ref().map(Rc::downgrade);
            view.needs_visible_frame = !f.stamp.native.visible;
            view.latest = Rc::new(f.scene.displayed_sources(f.stamp.sources));
            tw.install_scene(f.layout, f.stamp.captured);
            let elapsed = f.stamp.captured.elapsed();
            metrics::histogram!("gui.renderer.capture").record(f.stamp.capture_time);
            metrics::histogram!("gui.renderer.roundtrip").record(f.roundtrip);
            metrics::histogram!("gui.renderer.stage").record(f.stage_time);
            metrics::histogram!("gui.renderer.accept").record(elapsed);
            // Submission is not a screen timestamp. Native display probes
            // independently match each controlled output to a visible frame.
            log::trace!(target:"window::input_timing",
                "accepted-frame {} {} {} {} {} {} {} {} {} {} {}",
                f.ticket.generation,f.ticket.view,f.ticket.serial,f.stamp.capture_time.as_nanos(),
                f.roundtrip.as_nanos(),tw.last_frame_duration.as_nanos(),f.stage_time.as_nanos(),
                f.gpu_nanos,elapsed.as_nanos(),Image::retained(),usize::from(f.drawable.is_some()));
        }
        Ok(previous)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn queued_pointer_does_not_follow_an_identical_new_modal() {
        let original = Rc::new(7);
        let token = Some(Rc::downgrade(&original));
        assert!(same_modal(&token, Some(&original)));
        drop(original);
        assert!(!same_modal(&token, None));
        assert!(!same_modal(&token, Some(&Rc::new(7))));
        assert!(!same_modal(&None, Some(&Rc::new(7))));
        assert!(same_modal::<u8>(&None, None));
    }

    #[test]
    fn an_input_batch_cannot_suppress_focus_from_the_next_notification() {
        assert!(!dispatching_input());
        {
            let _outer = InputDispatch::enter();
            assert!(dispatching_input());
            drop(InputDispatch::enter());
            assert!(dispatching_input());
        }
        assert!(!dispatching_input());
    }

    #[test]
    fn split_navigation_and_opening_a_search_follow_a_terminal_press() {
        use config::keyassignment::{KeyAssignment::*, Pattern};
        for action in [
            ActivateTab(1),
            ActivatePaneByIndex(0),
            ActivateCommandPalette,
            Search(Pattern::CaseSensitiveString("x".into())),
        ] {
            assert!(needs_ordered_delivery(&action));
        }
        assert!(!needs_ordered_delivery(&PopKeyTable));
        assert!(!needs_ordered_delivery(&Multiple(vec![ActivateTab(1)])));
    }

    #[test]
    fn nested_shortcut_text_counts_towards_the_queue_bound() {
        use config::keyassignment::{KeyAssignment::Search, Pattern};
        use wezterm_dynamic::ToDynamic;
        let charge =
            |n| payload_bytes(&Search(Pattern::CaseSensitiveString("a".repeat(n))).to_dynamic());
        assert_eq!(charge(4097) - charge(1), 4096);
    }

    #[test]
    fn pressure_does_not_evict_already_queued_actions() {
        let mut queue = Vec::new();
        for event in [1u8, 2, 3] {
            assert!(can_queue(&mut queue, 3));
            queue.push(event);
        }
        assert!(!can_queue(&mut queue, 3));
        assert_eq!(queue, [1, 2, 3]);
        assert!(!can_queue::<u64>(&mut Vec::new(), 7));
    }

    #[test]
    fn the_same_close_hit_after_a_reorder_is_not_the_original_target() {
        use crate::termwindow::{UIItem, UIItemType};
        let hit = UIItem {
            x: 40,
            y: 5,
            width: 12,
            height: 12,
            item_type: UIItemType::CloseTab(1),
        };
        let before: Arc<[mux::tab::TabId]> = Arc::from([1, 2, 3]);
        let after: Arc<[mux::tab::TabId]> = Arc::from([1, 3, 2]);
        let saved = tab_binding(Some(&hit), &before);
        assert_eq!(saved, tab_binding(Some(&hit), &before));
        assert_ne!(saved, tab_binding(Some(&hit), &after));
        assert_eq!(tab_binding(None, &before), tab_binding(None, &after));
    }

    #[test]
    fn a_complete_set_is_a_bijection_including_no_unexpected_views() {
        let good = [4, 6];
        assert!(full_set(good.iter().copied(), [6, 4].iter().copied()));
        for bad in [&[][..], &[4], &[4, 4], &[4, 6, 6], &[4, 7], &[4, 6, 7]] {
            assert!(!full_set(good.iter().copied(), bad.iter().copied()));
        }
        assert!(!full_set(std::iter::empty(), std::iter::empty()));
    }
}
