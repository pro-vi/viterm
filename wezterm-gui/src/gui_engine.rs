//! The renderer is deliberately entered before configuration and app startup.

mod renderer;

pub fn entry() -> Option<anyhow::Result<()>> {
    let mut args = std::env::args_os().skip(1);
    let mode = args.next()?;
    if args.next().is_some() {
        return None;
    }
    if mode == "--window-host-info" {
        return Some(
            crate::engine_protocol::Identity::running().and_then(|info| {
                println!("{}", serde_json::to_string(&info)?);
                Ok(())
            }),
        );
    }
    if mode == "--gui-engine" {
        // The inherited stream is stdin. Discard other descriptors before
        // loading fonts, opening a GPU device or receiving any scene data.
        portable_pty::unix::close_random_fds();
        return Some(renderer::serve());
    }
    if mode == "--check-window-scene" {
        return Some(crate::window_host::check_scene());
    }
    if mode == "--check-gui-engine" {
        return Some(crate::window_host::check_engine());
    }
    None
}
