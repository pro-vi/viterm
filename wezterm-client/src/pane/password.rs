//! A single flight per connection. A slow reply must neither keep the
//! indication alive nor leave a queue of requests for a suspended server.
use super::ClientPane;
use crate::domain::ClientInner;
use codec::{GetPanePasswordInput, Pdu};
use mux::pane::{Pane, PaneId};
use mux::{Mux, MuxNotification};
use smol::Timer;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

const INTERVAL: Duration = Duration::from_millis(250);
const LIFETIME: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(crate) struct PasswordInput {
    focused: Option<PaneId>,
    focus_generation: usize,
    answer: Option<(Instant, bool)>,
    next_request: Option<Instant>,
    dirty: bool,
    running: bool,
    unsupported: bool,
}

impl PasswordInput {
    pub(crate) fn value(&self, pane: PaneId, now: Instant) -> Option<bool> {
        let (sent, value) = self.answer?;
        (self.focused == Some(pane) && now < sent + LIFETIME).then_some(value)
    }

    fn select(&mut self, pane: Option<PaneId>) {
        self.focused = pane;
        self.focus_generation += 1;
        self.answer = None;
        self.dirty = pane.is_some();
    }

    fn needed(&self) -> bool {
        // A late positive reply is too old to display but still warrants
        // a fresh question when the server starts responding again.
        !self.unsupported
            && self.focused.is_some()
            && (self.dirty || matches!(self.answer, Some((_, true))))
    }

    fn start(&mut self, now: Instant) -> Option<(PaneId, usize)> {
        if !self.needed() || self.next_request.is_some_and(|next| now < next) {
            return None;
        }
        self.dirty = false;
        self.next_request = Some(now + INTERVAL);
        Some((self.focused?, self.focus_generation))
    }

    fn receive(&mut self, generation: usize, sent: Instant, reply: Option<Pdu>) {
        let value = match reply {
            Some(Pdu::GetPanePasswordInputResponse(response)) => response.password_input,
            Some(Pdu::ErrorResponse(error)) if error.reason.starts_with("Error: invalid PDU ") => {
                self.unsupported = true;
                None
            }
            _ => None,
        };
        if self.focus_generation == generation {
            // Date the answer from the request. A reply that spent a second
            // in transit cannot re-enable the indication on arrival.
            self.answer = value.map(|value| (sent, value));
        }
    }
}

pub(super) fn focus(client: &Arc<ClientInner>, pane: PaneId, focused: bool) {
    let mut state = client.password_input.lock();
    if focused {
        state.select(Some(pane));
        schedule(client, &mut state);
    } else if state.focused == Some(pane) {
        state.select(None);
    }
}

pub(super) fn output(client: &Arc<ClientInner>, pane: PaneId) {
    let mut state = client.password_input.lock();
    if state.focused == Some(pane) {
        state.dirty = true;
        schedule(client, &mut state);
    }
}

pub(crate) fn reconnected(client: &Arc<ClientInner>) {
    let mut state = client.password_input.lock();
    state.unsupported = false;
    let pane = state.focused;
    state.select(pane);
    schedule(client, &mut state);
}

fn schedule(client: &Arc<ClientInner>, state: &mut PasswordInput) {
    if !state.running && state.needed() {
        state.running = true;
        promise::spawn::spawn(poll(Arc::downgrade(client))).detach();
    }
}

async fn poll(client: Weak<ClientInner>) {
    while let Some(inner) = client.upgrade() {
        let next = inner.password_input.lock().next_request;
        if let Some(next) = next {
            Timer::at(next).await;
        }

        let sent = Instant::now();
        let (local, generation) = {
            let mut state = inner.password_input.lock();
            match state.start(sent) {
                Some(request) => request,
                None => {
                    state.running = false;
                    return;
                }
            }
        };

        let pane = Mux::try_get().and_then(|mux| mux.get_pane(local));
        let remote = pane
            .as_ref()
            .and_then(|p| p.downcast_ref::<ClientPane>())
            .filter(|p| !p.is_dead())
            .map(|p| p.remote_pane_id);
        drop(pane);
        // Always drain the reply. Dropping an outstanding client promise
        // would make the reader tear down the whole connection.
        let reply = match remote {
            Some(pane_id) => inner
                .client
                .send_pdu(Pdu::GetPanePasswordInput(GetPanePasswordInput { pane_id }))
                .await
                .ok(),
            None => None,
        };

        let now = Instant::now();
        let mut state = inner.password_input.lock();
        let was_hidden = state.value(local, now) == Some(true);
        state.receive(generation, sent, reply);
        let hidden = state.value(local, now) == Some(true);
        if hidden {
            let weak = client.clone();
            promise::spawn::spawn(async move {
                Timer::at(sent + LIFETIME).await;
                if let Some(inner) = weak.upgrade() {
                    if inner.password_input.lock().answer == Some((sent, true)) {
                        invalidate(local);
                    }
                }
            })
            .detach();
        }
        let again = state.needed();
        state.running = again;
        drop(state);
        if hidden != was_hidden {
            invalidate(local);
        }
        if !again {
            return;
        }
    }
}

fn invalidate(pane: PaneId) {
    if let Some(mux) = Mux::try_get() {
        if let Some((_, window, _)) = mux.resolve_pane_id(pane) {
            mux.notify(MuxNotification::WindowInvalidated(window));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codec::{ErrorResponse, GetPanePasswordInputResponse};

    fn answer(value: Option<bool>) -> Option<Pdu> {
        Some(Pdu::GetPanePasswordInputResponse(
            GetPanePasswordInputResponse {
                password_input: value,
            },
        ))
    }

    #[test]
    fn expires_even_if_the_server_never_replies_again() {
        let now = Instant::now();
        let mut state = PasswordInput::default();
        state.select(Some(3));
        let (_, generation) = state.start(now).unwrap();
        state.receive(generation, now, answer(Some(true)));
        assert_eq!(state.value(3, now + Duration::from_millis(999)), Some(true));
        assert_eq!(state.value(3, now + Duration::from_secs(1)), None);
        assert_eq!(state.value(4, now), None);
    }

    #[test]
    fn a_late_positive_reply_needs_a_fresh_answer() {
        let now = Instant::now();
        let mut state = PasswordInput::default();
        state.select(Some(3));
        let (_, generation) = state.start(now).unwrap();
        let resumed = now + Duration::from_secs(2);
        state.receive(generation, now, answer(Some(true)));
        assert_eq!(state.value(3, resumed), None);
        state.start(resumed).unwrap();
        state.receive(generation, resumed, answer(Some(true)));
        assert_eq!(state.value(3, resumed), Some(true));
        state.select(None);
        assert_eq!(state.value(3, resumed), None);
        assert!(!state.needed());
    }

    #[test]
    fn refreshes_hidden_input_and_keeps_the_last_output() {
        let now = Instant::now();
        let mut state = PasswordInput::default();
        assert!(state.start(now).is_none());
        state.select(Some(1));
        let (_, generation) = state.start(now).unwrap();
        state.receive(generation, now, answer(Some(true)));
        assert!(state.start(now + Duration::from_millis(249)).is_none());
        state.start(now + Duration::from_millis(250)).unwrap();
        state.dirty = true;
        state.receive(generation, now + INTERVAL, answer(Some(false)));
        assert!(state.start(now + Duration::from_millis(499)).is_none());
        state.start(now + Duration::from_millis(500)).unwrap();
        state.receive(generation, now + 2 * INTERVAL, answer(Some(false)));
        assert!(!state.needed());
    }

    #[test]
    fn old_focus_cannot_restore_the_indication() {
        let now = Instant::now();
        let mut state = PasswordInput::default();
        state.select(Some(1));
        let (_, generation) = state.start(now).unwrap();
        state.select(None);
        assert!(!state.needed());
        state.select(Some(1));
        state.receive(generation, now, answer(Some(true)));
        assert_eq!(state.value(1, now), None);
        assert!(state.needed());
    }

    #[test]
    fn invalid_pdu_stops_queries_for_all_panes_on_this_connection() {
        let now = Instant::now();
        let mut state = PasswordInput::default();
        state.select(Some(1));
        let (_, generation) = state.start(now).unwrap();
        state.receive(
            generation,
            now,
            Some(Pdu::ErrorResponse(ErrorResponse {
                reason: "Error: invalid PDU Invalid { ident: 67 }".into(),
            })),
        );
        state.select(Some(2));
        assert!(state.start(now + INTERVAL).is_none());
        assert_eq!(state.value(2, now + INTERVAL), None);

        let mut other = PasswordInput::default();
        other.select(Some(1));
        let (_, generation) = other.start(now).unwrap();
        other.receive(
            generation,
            now,
            Some(Pdu::ErrorResponse(ErrorResponse {
                reason: "Error: no such pane 1".into(),
            })),
        );
        other.select(Some(2));
        assert!(other.start(now + INTERVAL).is_some());
    }
}
