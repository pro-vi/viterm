use crate::client::{Client, InputCharge};
use codec::*;
use mux::tab::TabId;
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::Arc;
use wezterm_term::{MouseButton, MouseEvent, MouseEventKind};

pub struct MouseState {
    pending: usize,
    queue: VecDeque<(MouseEvent, Option<InputCharge>)>,
    releases: Vec<(MouseButton, InputCharge)>,
    client: Client,
    remote_pane_id: TabId,
}

impl MouseState {
    pub fn new(remote_pane_id: TabId, client: Client) -> Self {
        Self {
            remote_pane_id,
            client,
            pending: 0,
            queue: VecDeque::new(),
            releases: Vec::new(),
        }
    }

    pub fn append(&mut self, event: MouseEvent) -> anyhow::Result<()> {
        let held = self.releases.iter().position(|(b, _)| *b == event.button);
        let button = matches!(
            event.button,
            MouseButton::Left | MouseButton::Right | MouseButton::Middle
        );
        // Each accepted macOS press holds its own release. If admission
        // failed, a later drag or release cannot start that gesture.
        if cfg!(target_os = "macos")
            && button
            && held.is_none()
            && event.kind != MouseEventKind::Press
        {
            anyhow::bail!("mouse button press was not queued");
        }
        if let Some((last, _)) = self.queue.back_mut() {
            if last.modifiers == event.modifiers {
                if last.kind == MouseEventKind::Move
                    && event.kind == MouseEventKind::Move
                    && last.button == event.button
                {
                    // Collapse any interim moves and just buffer up
                    // the last of them
                    *last = event;
                    return Ok(());
                }

                // Similarly, for repeated wheel scrolls, add up the deltas
                // rather than swamping the queue
                match (&last.button, &event.button) {
                    (MouseButton::WheelUp(a), MouseButton::WheelUp(b)) => {
                        last.button = MouseButton::WheelUp(a + b);
                        return Ok(());
                    }
                    (MouseButton::WheelDown(a), MouseButton::WheelDown(b)) => {
                        last.button = MouseButton::WheelDown(a + b);
                        return Ok(());
                    }
                    (MouseButton::WheelLeft(a), MouseButton::WheelLeft(b)) => {
                        last.button = MouseButton::WheelLeft(a + b);
                        return Ok(());
                    }
                    (MouseButton::WheelRight(a), MouseButton::WheelRight(b)) => {
                        last.button = MouseButton::WheelRight(a + b);
                        return Ok(());
                    }
                    _ => {}
                }
            }
        }
        // Admit both edges before sending the press. Later motion or a
        // large paste must not consume the slot needed by the release.
        let charge = match (event.kind, held) {
            (MouseEventKind::Release, Some(i)) => Some(self.releases.swap_remove(i).1),
            _ => self.client.reserve_mouse()?,
        };
        if event.kind == MouseEventKind::Press && button && held.is_none() {
            if let Some(release) = self.client.reserve_mouse()? {
                self.releases.push((event.button, release));
            }
        }
        self.queue.push_back((event, charge));
        log::trace!("MouseEvent {}: queued", self.queue.len());
        Ok(())
    }

    pub fn next(state: Arc<Mutex<Self>>) -> bool {
        let mut mouse = state.lock();
        let count = ready_events(mouse.pending, &mouse.queue);
        for _ in 0..count {
            mouse.dispatch(&state);
        }
        count > 0
    }

    /// Coalesce adjacent moves and wheel events only until another input
    /// arrives. A key or paste must not pass a queued button release.
    pub(super) fn before_write(state: &Arc<Mutex<Self>>) {
        let mut mouse = state.lock();
        while mouse.dispatch(state) {}
    }

    fn dispatch(&mut self, state: &Arc<Mutex<Self>>) -> bool {
        let Some((event, charge)) = self.queue.pop_front() else {
            return false;
        };
        self.pending += 1;
        let state = Arc::clone(state);
        let pending = super::begin_input();
        let Ok(reply) = self.client.enqueue_mouse_event(
            SendMouseEvent {
                pane_id: self.remote_pane_id,
                event,
            },
            charge,
        ) else {
            self.pending -= 1;
            log::warn!("Cannot queue mouse input on the terminal connection");
            return false;
        };
        promise::spawn::spawn(async move {
            let _pending = pending;
            reply.await.ok();
            state.lock().pending -= 1;
            Self::next(state);
        })
        .detach();
        true
    }
}

// A subsequent focus transfer can make the terminal synthesize a
// release at its origin. Put the real release and all preceding motion
// on the wire before another pane can claim focus.
fn ready_events(pending: usize, queue: &VecDeque<(MouseEvent, Option<InputCharge>)>) -> usize {
    if queue
        .back()
        .is_some_and(|(event, _)| event.kind == MouseEventKind::Release)
    {
        queue.len()
    } else if pending == 0 {
        queue.len().min(1)
    } else {
        0
    }
}

#[test]
fn a_button_release_cannot_wait_for_the_press_reply() {
    let event = |kind| {
        (
            MouseEvent {
                kind,
                button: MouseButton::Left,
                x: 17,
                y: 5,
                x_pixel_offset: 2,
                y_pixel_offset: 0,
                modifiers: wezterm_term::KeyModifiers::NONE,
            },
            None,
        )
    };
    let mut queue = VecDeque::from([event(MouseEventKind::Move)]);
    assert_eq!(ready_events(1, &queue), 0);
    assert_eq!(ready_events(0, &queue), 1);
    queue.push_back(event(MouseEventKind::Release));
    assert_eq!(ready_events(1, &queue), 2);
    queue.pop_front();
    assert_eq!(ready_events(2, &queue), 1);
    queue.clear();
    assert_eq!(ready_events(0, &queue), 0);
}
