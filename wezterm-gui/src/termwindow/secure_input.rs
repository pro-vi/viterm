use super::TermWindow;
use std::sync::Arc;
use window::Window;

#[derive(Clone, Copy)]
struct InputTarget {
    app_active: bool,
    key_window: bool,
    focused: bool,
    detect_password_input: bool,
    modal: bool,
    pane_receives_keys: bool,
}

impl InputTarget {
    fn recipient<T>(self, pane: Option<T>) -> Option<T> {
        pane.filter(|_| {
            self.app_active
                && self.key_window
                && self.focused
                && self.detect_password_input
                && !self.modal
                && self.pane_receives_keys
        })
    }
}

impl TermWindow {
    /// Recompute after dispatch, including assignments that opened an
    /// overlay or changed tabs, and notifications from the mux.
    pub(crate) fn update_password_input(&mut self, window: &Window) {
        #[cfg(target_os = "macos")]
        let (app_active, key_window) = window.keyboard_focus();
        #[cfg(not(target_os = "macos"))]
        let (app_active, key_window) = {
            let _ = window;
            (true, true)
        };
        let pane = self.get_active_pane_no_overlay();
        // Copy mode can have the same pane id as the pane it covers.
        let pane_receives_keys = pane.as_ref().is_some_and(|pane| {
            self.get_active_pane_or_overlay()
                .is_some_and(|recipient| Arc::ptr_eq(pane, &recipient))
        });
        let target = InputTarget {
            app_active,
            key_window,
            focused: self.focused.is_some(),
            detect_password_input: self.config.detect_password_input,
            modal: self.get_modal().is_some(),
            pane_receives_keys,
        };
        let recipient = target.recipient(pane);
        self.update_password_input_client(recipient.as_ref());
        #[cfg(target_os = "macos")]
        self.update_secure_input(window, recipient.and_then(|pane| pane.password_input()));
    }

    #[cfg(target_os = "macos")]
    fn update_secure_input(&mut self, window: &Window, password_input: Option<bool>) {
        use super::TermWindowNotif;
        use smol::Timer;
        use std::time::{Duration, Instant};
        use window::WindowOps;

        let held = window.set_secure_input(password_input == Some(true));

        // readpassphrase can print its final newline before restoring
        // echo. There may be no further output to tell us to release.
        if held && !self.secure_input_timer_pending {
            self.secure_input_timer_pending = true;
            let window = window.clone();
            let deadline = Instant::now() + Duration::from_millis(200);
            promise::spawn::spawn(async move {
                Timer::at(deadline).await;
                window.notify(TermWindowNotif::Apply(Box::new(|tw| {
                    tw.secure_input_timer_pending = false;
                })));
            })
            .detach();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::InputTarget;

    #[test]
    fn only_a_focused_hidden_prompt_wants_secure_input() {
        let target = InputTarget {
            app_active: true,
            key_window: true,
            focused: true,
            detect_password_input: true,
            modal: false,
            pane_receives_keys: true,
        };
        assert_eq!(target.recipient(Some(true)), Some(true));
        assert_eq!(target.recipient(Some(false)), Some(false));
        assert_eq!(target.recipient(None::<bool>), None);
        for blocked in [
            InputTarget {
                app_active: false,
                ..target
            },
            InputTarget {
                key_window: false,
                ..target
            },
            InputTarget {
                focused: false,
                ..target
            },
            InputTarget {
                detect_password_input: false,
                ..target
            },
            InputTarget {
                modal: true,
                ..target
            },
            InputTarget {
                pane_receives_keys: false,
                ..target
            },
        ] {
            assert_eq!(blocked.recipient(Some(true)), None);
        }
    }
}
