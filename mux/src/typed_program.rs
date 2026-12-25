//! The program that a person types into.
//!
//! In a mux server whose threads run ahead of others (`set_app_role` of
//! `promise::priority`), that program does so too, from the first input until the
//! client that typed is told of a focus in another pane or disconnects, or another
//! program is typed into.  The server raises at most one at a time.  Focus alone raises
//! nothing, so that a client can pass through its panes without raising each program
//! on the way.

use crate::client::ClientId;
use crate::pane::{Pane, PaneId};
use crate::Mux;
use promise::priority::{has_app_role, RaisedProgram};
use std::sync::Arc;

pub(crate) struct TypedProgram {
    /// Who types into it
    client_id: Arc<ClientId>,
    pane_id: PaneId,
    program: RaisedProgram,
}

// All of this runs on the main thread.  No lock of the mux is held during a call to
// the kernel, because ordinary threads wait for some of these locks.
impl Mux {
    /// Call this when a client has sent a key to a pane, before the pane gets it.  The
    /// key itself shows where the person is.
    pub fn key_from(&self, client_id: &Arc<ClientId>, pane: &dyn Pane) {
        // When the sender has left already, nothing would lower the program again.
        if !has_app_role() || !self.clients.lock().contains_key(client_id) {
            return;
        }
        let front = pane.get_foreground_process_id();
        if let Some(typed) = self.typed_program.lock().as_mut() {
            if Some(typed.program.pid()) == front {
                typed.client_id = Arc::clone(client_id);
                return;
            }
        }

        self.lower_typed_program();
        match front.map(RaisedProgram::raise) {
            Some(Ok(program)) => {
                let typed = TypedProgram {
                    client_id: Arc::clone(client_id),
                    pane_id: pane.pane_id(),
                    program,
                };
                self.typed_program.lock().replace(typed);
            }
            Some(Err(err)) => log::debug!("not raising the program that is typed into: {err:#}"),
            None => {}
        }
    }

    /// The same for text, a paste or a mouse event.  A client can send these to a pane
    /// that nobody looks at, so they count only in the pane of the raised program, if
    /// this client typed there last, and otherwise in the one that it has reported as
    /// focused.  That report can be out of date, because a window also follows a focus
    /// that another client sets.
    pub fn input_from(&self, client_id: &Arc<ClientId>, pane: &dyn Pane) {
        let typed_into = self
            .typed_program
            .lock()
            .as_ref()
            .filter(|typed| typed.client_id == *client_id)
            .map(|typed| typed.pane_id);
        let focused = || self.clients.lock().get(client_id)?.focused_pane_id;
        if typed_into.or_else(focused) == Some(pane.pane_id()) {
            self.key_from(client_id, pane);
        }
    }

    /// Call this when a client is told which pane has the focus, whoever moved it.  The
    /// window that holds the pane then shows it.  Some clients are told later than
    /// others, so only what the typing one is told counts.
    pub fn client_follows_focus(&self, client_id: &ClientId, pane_id: PaneId) {
        self.lower_typed_program_if(|typed| {
            *typed.client_id == *client_id && typed.pane_id != pane_id
        });
    }

    pub(crate) fn typing_client_left(&self, client_id: &ClientId) {
        self.lower_typed_program_if(|typed| *typed.client_id == *client_id);
    }

    fn lower_typed_program_if(&self, is_over: impl FnOnce(&TypedProgram) -> bool) {
        let is_over = self.typed_program.lock().as_ref().map_or(false, is_over);
        if is_over {
            self.lower_typed_program();
        }
    }

    pub fn lower_typed_program(&self) {
        let typed = self.typed_program.lock().take();
        drop(typed);
    }
}

#[cfg(all(test, target_os = "macos"))]
mod test {
    use crate::client::ClientId;
    use crate::domain::{Domain, LocalDomain};
    use crate::pane::{CachePolicy, Pane};
    use crate::Mux;
    use portable_pty::CommandBuilder;
    use promise::priority::set_app_role;
    use std::process::Command;
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use wezterm_term::TerminalSize;

    const NO_ROLE: i32 = 0;
    const ON_SCREEN: i32 = 2;
    const OTHER: i32 = 4;

    /// Runs `test` in a process of its own, which macOS counts as an app.  A role
    /// belongs to the whole process, and other tests of this crate change it.  `name`
    /// is the path of the calling test.
    fn in_an_app(name: &str, test: impl FnOnce(&Arc<Mux>)) {
        const MARK: &str = "TYPED_PROGRAM_TEST";
        const PASSED: i32 = 77; // not what a run without any test ends with
        if std::env::var_os(MARK).is_none() {
            let status = Command::new("/usr/sbin/taskpolicy")
                .arg("-a")
                .arg(std::env::current_exe().unwrap())
                .args(["--exact", name])
                .env(MARK, "1")
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(PASSED));
            return;
        }

        // Do not make a link for an ssh agent in the runtime folder of the person who
        // runs the test.
        config::use_this_configuration(config::Config {
            mux_enable_ssh_agent: false,
            ..config::Config::default_config()
        });
        // A pane reports the end of its program, but nothing here has to know.
        promise::spawn::set_schedulers(Box::new(drop), Box::new(drop));
        set_app_role(true).unwrap();
        let mux = Arc::new(Mux::new(None));
        Mux::set_mux(&mux);
        test(&mux);
        std::process::exit(PASSED);
    }

    fn open_pane(script: &str) -> Arc<dyn Pane> {
        let mut command = CommandBuilder::new("/bin/sh");
        command.args(["-c", script]);
        let domain = LocalDomain::new("test").unwrap();
        let pane = domain.spawn_pane(TerminalSize::default(), Some(command), None);
        smol::block_on(pane).unwrap()
    }

    fn add_client(mux: &Mux) -> Arc<ClientId> {
        let client_id = Arc::new(ClientId::new());
        mux.register_client(Arc::clone(&client_id));
        client_id
    }

    /// Waits until the programs in the pane have said "ready" this often, and returns the
    /// pid of the one in front.  A program that has not said it can still be in `exec`,
    /// and macOS can lose a role that is given then (26.7.1).  Does not ask for the pid
    /// as `key_from` does, so that it cannot refresh an answer that `key_from` should
    /// not have kept.
    fn front_when_ready(pane: &Arc<dyn Pane>, times: usize) -> u32 {
        let start = Instant::now();
        loop {
            let (_, lines) = pane.get_lines(0..24);
            let ready = lines.iter().filter(|line| line.as_str().trim() == "ready");
            if ready.count() >= times {
                let program = pane.get_foreground_process_info(CachePolicy::FetchImmediate);
                if let Some(program) = program {
                    return program.pid;
                }
            }
            // Only a test that has already failed waits this long.
            assert!(start.elapsed() < Duration::from_secs(60), "{:?}", lines);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    const PRIO_DARWIN_ROLE: i32 = 6; // XNU's sys/resource_private.h

    fn role(pid: u32) -> i32 {
        unsafe { libc::getpriority(PRIO_DARWIN_ROLE, pid) }
    }

    fn set_role(pid: u32, role: i32) {
        assert_eq!(unsafe { libc::setpriority(PRIO_DARWIN_ROLE, pid, role) }, 0);
    }

    #[test]
    fn input_raises_the_program_in_front_of_the_focused_pane() {
        in_an_app(
            "typed_program::test::input_raises_the_program_in_front_of_the_focused_pane",
            |mux| {
                let person = add_client(mux);
                let agent = add_client(mux);
                // With `set -m`, the shell puts a program that it runs in front.
                let pane = open_pane(
                    "set -m; echo ready; read line; \
                     /bin/sh -c 'echo ready; read line'; echo ready; read line",
                );
                let other_pane = open_pane("echo ready; read line");
                let shell = front_when_ready(&pane, 1);
                let other_program = front_when_ready(&other_pane, 1);

                mux.record_focus_for_client(&person, pane.pane_id());
                assert_eq!(role(shell), NO_ROLE);
                mux.input_from(&agent, &*pane);
                assert_eq!(role(shell), NO_ROLE);
                mux.record_focus_for_client(&agent, other_pane.pane_id());
                mux.input_from(&agent, &*pane);
                assert_eq!(role(shell), NO_ROLE);
                mux.input_from(&person, &*pane);
                assert_eq!(role(shell), ON_SCREEN);

                // More input to the same program does nothing, so it does not undo what
                // another process did.
                set_role(shell, NO_ROLE);
                mux.input_from(&person, &*pane);
                assert_eq!(role(shell), NO_ROLE);
                set_role(shell, ON_SCREEN);

                pane.writer().write_all(b"\n").unwrap();
                let child = front_when_ready(&pane, 2);
                assert_ne!(child, shell);
                assert_eq!([role(shell), role(child)], [ON_SCREEN, NO_ROLE]);
                // The program in front cannot be raised, because it has a role.
                set_role(child, OTHER);
                mux.input_from(&person, &*pane);
                assert_eq!([role(shell), role(child)], [NO_ROLE, OTHER]);
                set_role(child, NO_ROLE);
                mux.input_from(&person, &*pane);
                assert_eq!([role(shell), role(child)], [NO_ROLE, ON_SCREEN]);

                assert_eq!(unsafe { libc::kill(child as i32, libc::SIGKILL) }, 0);
                assert_eq!(front_when_ready(&pane, 3), shell);
                assert_eq!(role(shell), NO_ROLE);
                mux.input_from(&person, &*pane);
                assert_eq!(role(shell), ON_SCREEN);

                // An agent that focuses a pane before it sends text takes the raise there.
                mux.input_from(&agent, &*other_pane);
                assert_eq!([role(shell), role(other_program)], [NO_ROLE, ON_SCREEN]);
            },
        );
    }

    #[test]
    fn a_key_shows_where_a_client_types() {
        in_an_app(
            "typed_program::test::a_key_shows_where_a_client_types",
            |mux| {
                let person = add_client(mux);
                let pane = open_pane(
                    "set -m; echo ready; read line; /bin/sh -c 'echo ready; read line'; read line",
                );
                let reported_pane = open_pane("echo ready; read line");
                let shell = front_when_ready(&pane, 1);
                let reported_program = front_when_ready(&reported_pane, 1);
                mux.record_focus_for_client(&person, reported_pane.pane_id());

                mux.input_from(&person, &*pane);
                assert_eq!([role(shell), role(reported_program)], [NO_ROLE, NO_ROLE]);
                mux.key_from(&person, &*pane);
                assert_eq!([role(shell), role(reported_program)], [ON_SCREEN, NO_ROLE]);
                // Other input now counts there too, and no longer in the reported pane.
                mux.input_from(&person, &*reported_pane);
                assert_eq!([role(shell), role(reported_program)], [ON_SCREEN, NO_ROLE]);
                pane.writer().write_all(b"\n").unwrap();
                let child = front_when_ready(&pane, 2);
                mux.input_from(&person, &*pane);
                assert_eq!([role(shell), role(child)], [NO_ROLE, ON_SCREEN]);
            },
        );
    }

    #[test]
    fn the_program_is_lowered_when_the_typing_client_leaves_it() {
        in_an_app(
            "typed_program::test::the_program_is_lowered_when_the_typing_client_leaves_it",
            |mux| {
                let [person, another, agent] = [(); 3].map(|_| add_client(mux));
                let pane = open_pane("echo ready; read line");
                let other_pane = open_pane("echo ready; read line");
                let program = front_when_ready(&pane, 1);
                let type_as = |client: &Arc<ClientId>| {
                    mux.key_from(client, &*pane);
                    assert_eq!(role(program), ON_SCREEN);
                };

                type_as(&person);
                mux.client_follows_focus(&person, pane.pane_id());
                mux.input_from(&agent, &*pane);
                mux.client_follows_focus(&agent, other_pane.pane_id());
                mux.unregister_client(&agent);
                assert_eq!(role(program), ON_SCREEN);
                mux.client_follows_focus(&person, other_pane.pane_id());
                assert_eq!(role(program), NO_ROLE);
                mux.client_follows_focus(&person, pane.pane_id());
                assert_eq!(role(program), NO_ROLE);

                // It belongs to the one who typed last.
                type_as(&person);
                type_as(&another);
                mux.client_follows_focus(&person, other_pane.pane_id());
                assert_eq!(role(program), ON_SCREEN);
                mux.unregister_client(&another);
                assert_eq!(role(program), NO_ROLE);
                mux.key_from(&another, &*pane);
                assert_eq!(role(program), NO_ROLE);

                type_as(&person);
                set_app_role(false).unwrap();
                mux.lower_typed_program();
                assert_eq!(role(program), NO_ROLE);
                mux.key_from(&person, &*pane);
                assert_eq!(role(program), NO_ROLE);
            },
        );
    }
}
