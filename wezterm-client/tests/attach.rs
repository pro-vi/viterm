//! Attaches a domain for real, to a server that takes the connection and never
//! answers. The threads of an attach outlive it, so this has a process of its
//! own.
#![cfg(unix)]

use config::UnixDomain;
use futures::FutureExt;
use mux::domain::{Domain, DomainState};
use mux::Mux;
use promise::spawn::SimpleExecutor;
use std::os::unix::net::UnixListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wezterm_client::domain::{ClientDomain, ClientDomainConfig};

/// Run the main thread's tasks until `test` has a value, or for ten seconds.
fn wait_for<T>(executor: &SimpleExecutor, mut test: impl FnMut() -> Option<T>) -> Option<T> {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(10) {
        // A tick waits for a task, so there is always one more.
        promise::spawn::spawn_into_main_thread(async {}).detach();
        executor.tick().unwrap();
        if let Some(value) = test() {
            return Some(value);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    None
}

#[test]
fn one_attach_runs_at_a_time_and_a_detach_cancels_it() {
    config::use_test_configuration();
    let mux = Arc::new(Mux::new(None));
    Mux::set_mux(&mux);
    let executor = SimpleExecutor::new();

    let path = std::env::temp_dir().join(format!("wezterm-attach-{}.sock", std::process::id()));
    std::fs::remove_file(&path).ok();
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();

    let domain = Arc::new(ClientDomain::new(ClientDomainConfig::Unix(UnixDomain {
        name: "silent".to_string(),
        socket_path: Some(path.clone()),
        no_serve_automatically: true,
        ..Default::default()
    })));
    let registered: Arc<dyn Domain> = domain.clone();
    mux.add_domain(&registered);

    let outcome = Arc::new(Mutex::new(None));
    promise::spawn::spawn({
        let (domain, outcome) = (domain.clone(), outcome.clone());
        async move {
            let result = domain.attach(None).await;
            outcome.lock().unwrap().replace(result);
        }
    })
    .detach();
    let connection = wait_for(&executor, || listener.accept().ok());
    assert!(connection.is_some());
    assert!(outcome.lock().unwrap().is_none());

    let second = domain.attach(None).now_or_never();
    let error = second.expect("fails at once").unwrap_err().to_string();
    assert!(error.contains("already being attached"), "{}", error);

    domain.detach().unwrap();
    let ended = wait_for(&executor, || outcome.lock().unwrap().take());
    let error = ended.expect("ends when detached").unwrap_err().to_string();
    assert!(error.contains("detached"), "{}", error);
    assert!(domain.state() == DomainState::Detached);

    // Both of these are dropped before they end, which frees the domain too.
    for _ in 0..2 {
        assert!(domain.attach(None).now_or_never().is_none());
    }
    std::fs::remove_file(&path).ok();
}
