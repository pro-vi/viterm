# Let a window be replaced while its tab bar's overlay is hidden

The GUI's control socket says whether a window's process can be replaced. It
said no whenever the window's command overlay had a command, shown or hidden,
because the command ends with the process and only a key started it again. A
monitor that is opened once and hidden again so kept its window from being
replaced for the rest of the day.

## Behavior

With `command_overlay_tab` the tab bar of every window offers a command for the
overlay. A window can now be replaced while its overlay is hidden and runs that
command: the command ends, and the item in the new window starts it again. The
label is left out of the comparison, because a key may give the command another
one. An overlay that is shown, or that runs another command, still keeps the
window.

It needs the control socket and the rule for the command drawer.

## Evidence

- `cargo fmt --all -- --check` passes, and so does `cargo test` for wezterm-gui
  (242).
- `a_reopen_waits_for_an_overlay_but_not_for_the_hidden_one_of_the_tab_bar` was
  seen to fail with each part of the rule taken out: that a shown overlay
  counts, that the commands are compared, and that the label is not.
- In a virtual machine, on a build with this change and others, a window
  attached to a mux server of its own is not replaced while its monitor is
  shown, is replaced once it is hidden, and the item in the new window starts
  the monitor again. A hidden command of a key still keeps the window.

## How it was tested

An AI coding agent wrote the code and ran the checks, including the GUI
tests with synthetic events. No manual hardware test is claimed. Only macOS
with the WebGPU renderer was tested.
