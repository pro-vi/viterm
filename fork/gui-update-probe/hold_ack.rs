// Disposable test archive only. Append this function to
// wezterm-gui/src/window_host/presentation.rs and insert
// hold_ack(generation).await; immediately before
// super::operate(|host| host.presented(generation));
// Build and sign this copy for deferred-card, deferred-filter and deferred-input.
async fn hold_ack(generation: u64) {
    if let Ok(exe) = std::env::current_exe().and_then(|p| p.canonicalize()) {
        if let Some(root) = exe.ancestors().nth(4) {
            if root.starts_with("/private/tmp")
                && root
                    .file_name()
                    .and_then(|v| v.to_str())
                    .is_some_and(|s| s.starts_with("window-engine-"))
                && root.join("wait-for-ack").is_file()
            {
                std::fs::write(root.join("ack-held"), generation.to_string()).unwrap();
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(28);
                while root.join("wait-for-ack").exists() && std::time::Instant::now() < deadline {
                    smol::Timer::after(std::time::Duration::from_millis(20)).await;
                }
            }
        }
    }
}
