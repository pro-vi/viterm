# Do not let a closed drawer's strip keep a window from being replaced

The GUI's control socket says whether a window's process can be replaced:
ending the process ends the commands that run in its own local domain. It
allowed that only when there was no such command, and it knew of the command
overlay alone. With `command_drawer_strip` a command runs in every window all
the time, so no window could be replaced.

## Behavior

The commands of the overlay and of the drawer are both listed, so an update of
the renderer accounts for each. A window can be replaced while its drawer is
closed and `command_drawer_strip` is set, because the next window starts that
command by itself. It is still refused while the drawer is shown, while a
command overlay has a command, shown or hidden, and for a drawer without a
strip, because only a key starts those again.

It needs the control socket of the in-place GUI update and the strip.

## Evidence

- `cargo fmt --all -- --check` passes, and so do `cargo test` for config (22)
  and wezterm-gui (241).
- `a_reopen_waits_for_every_command_but_that_of_a_closed_strip` covers each
  case above. Each of its six assertions was seen to fail with the part of the
  rule that it covers taken out.
- On a debug build of this branch, two windows with a strip, attached to a mux
  server of their own: a replacement is refused while one drawer is open and
  succeeds once it is closed, the new windows start strips of their own and
  the old strips' programs end. The renderer alone is replaced with the drawer
  open and closed, and the same programs go on.
- The drawer's GUI test passes on the same build, with a strip and without.

## How it was tested

An AI coding agent wrote the code and ran the checks, including the GUI
tests with synthetic events. No manual hardware test is claimed. Only macOS
with the WebGPU renderer was tested.
