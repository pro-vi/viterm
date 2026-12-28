# Say what keeps a window's process from being replaced

The control socket answered an inspection for a replacement with yes or no. The
window knew why it said no, and dropped it, so a caller could only list
everything that a no can mean.

## Behavior

A refusal carries `retirement_blocker`, with the reason that the check of the
window found, for example `pending terminal input`, or with the place of a
command that would end, `command overlay` or `command drawer`. For a command it
carries the terminal device too, by which a caller can find the program. No
command and no text of a pane goes over the socket. An answer from the cache,
and one that allows the replacement, has no such field.

It needs the control socket and the rules for the overlay and the drawer.

## Evidence

- `cargo fmt --all -- --check` passes, and so does `cargo test` for wezterm-gui
  (243).
- `a_reply_says_what_is_in_the_way_only_when_it_was_looked_for` covers what is
  sent for a command, for another reason, and by an answer from the cache.
- In a virtual machine, on a build with this change and others, a caller finds
  the program of a shown overlay by the device in the reply, and that of a
  hidden overlay started by a key.

## How it was tested

An AI coding agent wrote the code and ran the checks, including the GUI
tests with synthetic events. No manual hardware test is claimed. Only macOS
with the WebGPU renderer was tested.
