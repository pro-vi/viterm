# mux: recompute workspace pane counts when moving a window between workspaces

`Window::set_workspace` updated `Window::workspace` and emitted
`MuxNotification::WindowWorkspaceChanged` without refreshing
`Mux::num_panes_by_workspace`. Because `Mux::is_workspace_empty` reads only
`num_panes_by_workspace`, moving an existing window into a newly named
workspace left its cached pane count at zero, causing
`FrontEnd::reconcile_workspace` to treat that workspace as empty and bounce
back to another workspace when switching to it.

This change adds `Mux::set_window_workspace(&self, window_id, workspace) -> bool`:

- Acquires `self.windows.write()`, updates the target window via
  `Window::set_workspace_without_notify`, and drops the write guard before
  calling `self.recompute_pane_count()`.
- Emits `MuxNotification::WindowWorkspaceChanged(window_id)` only after the
  cached workspace pane counts reflect the move (and skips notification on a
  no-op move to the current workspace).
- Routes `lua-api-crates/mux/src/window.rs` (`MuxWindow:set_workspace`),
  `wezterm-client/src/client.rs` (`Pdu::WindowWorkspaceChanged`), and
  `wezterm-mux-server-impl/src/sessionhandler.rs` (`Pdu::SetWindowWorkspace`)
  through `Mux::set_window_workspace`.
- Updates `Mux::rename_workspace` to emit `WindowWorkspaceChanged` for moved
  windows after `recompute_pane_count()`.
- Documents `Window::set_workspace` to prefer `Mux::set_window_workspace` so
  callers keep cached workspace pane counts in sync.

Validation on `unit/workspace-pane-count` (`2b0bd3211`):

- `cargo fmt --all -- --check`: clean.
- `cargo test -p mux --lib`: 5 passed, 0 failed (including
  `workspace_pane_count_tests::set_window_workspace_updates_pane_counts_before_notify`,
  which verifies non-empty target workspace before subscriber notification,
  no-op silence, emptying the source workspace when its last window moves, and
  unknown window id handling).
- `cargo check -p wezterm-gui -p wezterm-mux-server`: clean.

An AI coding agent implemented the fix and unit test and ran the automated
checks. No upstream submission has been made.
