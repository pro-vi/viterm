# Show a command beside a window's tabs

A program that says something about the current tab, such as a list of the
project's other tabs, has nowhere to sit. A split belongs to one tab and
resizes the panes beside it. The pane that `ToggleCommandOverlay` shows
covers the whole tab and hides when the tab changes.

## Behavior

`ToggleCommandDrawer { command, cols }` shows a pane over the left columns
of the tab area, or hides it. The pane belongs to no tab. While shown it has
the keyboard, and it stays shown when another tab is activated. The tab's
panes are covered, not resized, so their programs see no size change. A
press on the tab beside the drawer hides it and goes no further.

Hiding leaves the command running. The drawer closes when its command ends,
and the next use starts it again. `window:is_command_drawer_shown()` reports
the state, and `user-var-changed` fires for the drawer's pane, so its program
can ask to be hidden.

It is stacked on `ToggleCommandOverlay` and shares its code for a command in
a pane that belongs to no tab. Without a key bound to it nothing changes.

## Evidence

On a debug build of this branch, `cargo fmt --all -- --check` and
`cargo test -p config -p wezterm-gui` passed. The new unit tests cover which
panes are painted in a layer above the ones they cover, and the limit that
keeps a drawer no wider than the tab area.

In a macOS VM, scripted keys and clicks drove a WebGPU window attached to a
separate Unix mux server with two tabs, one of them split. All 23 checks
passed. They cover showing and hiding by key, the keyboard going to the
drawer and not to the tab, three clicks inside it, a click beside it that
hides it and reaches no pane, a change of tab while it is shown, a window
resize, closing it, and starting its program again. No pane of a tab
changed size.

## How it was tested

An AI coding agent wrote the code and ran the checks, including the GUI
tests with synthetic events. No manual hardware test is claimed. Only macOS
with the WebGPU renderer was tested.
