# Announce the focused pane of a promoted client even if another client set it

A client records the pane that the server says is focused, so that applying it
is not echoed back as a new `SetFocusedPane`. A client that attached passively,
to replace a window that is still in use, keeps that record too. If the focus
moved while it waited, the record already holds the pane that it has in focus
when it is promoted, so it never announces that pane.

The server then lists the client without a focused pane, and `wezterm cli`
commands that are given no pane id have none to act on, until the focus moves
to another pane.

## Behavior

The promotion clears the record. The next paint, which the promotion asks for,
announces the focused pane. Nothing changes for a client that did not attach
passively.

It needs the record of wezterm/wezterm#7871 and the promotion of the passive
attach.

## Evidence

- `cargo fmt --all -- --check` passes, and so do `cargo test -p wezterm-client`
  (14) and `cargo check -p wezterm-gui`.
- In a macOS VM, a window moved the focus while its replacement was being
  prepared. Without this change the server still had no focused pane for the
  new window two minutes after it took over.

No unit test covers it, because the record sits in `ClientInner`, which holds a
live connection.

## How it was tested

An AI coding agent wrote the code and ran the checks, including the GUI
test with synthetic events. No manual hardware test is claimed. Only macOS was
tested.
