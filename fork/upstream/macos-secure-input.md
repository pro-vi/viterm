# Hold Secure Event Input while a macOS window takes hidden input

WezTerm can draw a lock cursor at a password prompt. On macOS the lock
alone leaves the system's Secure Event Input setting unchanged. An input
method that checks that setting has no indication that the prompt is
hiding input. Leaving the setting on after the prompt could interfere
with shortcuts in other applications.

## Behavior

With `detect_password_input` enabled, the active application's key window
asks for Secure Event Input while the pane receiving keys has terminal
echo off and canonical input on. A pane without a live child or a known
terminal mode makes no request. A modal or an overlay takes the keys away
from the pane, even if the overlay uses the same pane ID.

The AppKit connection holds at most one counted reference for the
process. It changes its record only after a successful Carbon call.
Losing focus, closing the window, turning the option off and shutting down
release the reference. A late event from the old window cannot release a
reference held by the new one.

A program can print its last newline before restoring echo and then
produce no more output. While holding the reference the window checks
again every 200 ms, even in that silence. Detection still depends on a
window or terminal event to notice the start of a prompt. A program that
turns off canonical input does not meet the test.

## Prerequisites

This works on its own for local panes. A pane on a mux server also needs
a client and server that report the pane's input mode. That change can
be applied separately. Other platforms make no Carbon calls.

## Evidence

- At `4427f1e44`, `cargo fmt --all -- --check` and `cargo test` for window,
  mux and wezterm-gui passed. The tests exercise redundant requests, two
  windows, failed calls, shutdown and each condition on the input recipient.
- In a macOS virtual machine, a program on a real PTY disabled echo,
  printed a prompt, accepted a made-up word and restored echo silently.
  Another process read `IsSecureEventInputEnabled` and checked the holder
  PID in the I/O Registry. In 19 cases the window held the flag only
  where expected. Silent release took at most 204 ms in these runs.
- Switching panes, tabs, windows or applications, opening copy mode, the
  launcher or the command palette and disabling the option all released
  the flag. So did closing the pane or window, child exit with the pane
  retained, normal quit, SIGABRT and SIGKILL. The flag stayed off with
  the option disabled and in noncanonical mode.
- A separate instrumented build paused during shutdown. The flag was
  already off before process exit, including on the error path. Omitting
  the disable call after the prompt made each of 14 local release checks
  fail.

## How it was tested

An AI coding agent wrote the change and ran the automated checks. The
window tests used WebGPU on macOS. They measured the system flag and
its holder, without recording keystrokes or using real credentials.
No manual test is claimed.

