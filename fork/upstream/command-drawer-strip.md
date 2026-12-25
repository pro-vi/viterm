# Keep a closed command drawer in view

A program in the `ToggleCommandDrawer` drawer can say which tab waits for an
answer, but only once a key has shown it. While the drawer is closed nothing
of it is in view.

## Behavior

`command_drawer_strip { command, cols }` keeps that many columns free at the
left edge of the window, beside the tab area, on every tab. The drawer's
command starts with the window. While the drawer is closed its pane is drawn in
those columns, that narrow and without the keyboard. `ToggleCommandDrawer`
widens the same pane over the strip and the tab and gives it the keyboard, and
closing it returns it to the strip. The room is taken once, as padding is, so
showing the drawer, hiding it and changing tabs resize no pane of a tab.

A press on the strip goes to its program and moves no focus. The program is
told in `WEZTERM_WINDOW` which window it belongs to, because the mux knows no
window for its pane, and it is started again when the window shows another
workspace. When it ends, or could not be started, the strip stays empty until
the next toggle or a reload of the config; a failed start is logged, and the
next toggle shows its message. A reload that changes the command ends the old
program and starts the new one. A close action on the shown drawer ends the
program and puts a new one in the strip.

It is stacked on `ToggleCommandDrawer`. Without the option nothing changes,
except that `PaneSelect` no longer labels a shown drawer, which could not be
chosen.

## Evidence

On a debug build of this branch, `cargo fmt --all -- --check` and
`cargo test -p config -p wezterm-gui` passed. A new unit test covers where the
tab area starts with a strip and without one.

In a macOS VM, scripted keys and clicks drove a WebGPU window attached to a
separate Unix mux server with two tabs, one of them split. All 24 checks
passed. They cover the strip at the window's start, the keyboard staying with
the tab, clicks on the strip and on the tab's first column, a change of tab,
showing the drawer and returning it to the strip with the same program, the
command overlay beside it, a smaller window, full screen, closing the drawer,
and its program being killed. No pane of a tab changed size when the drawer was
shown or hidden or the tab changed. The 23 checks of the drawer without a strip
passed on the same build.

A review then led to fixes for what is drawn in the strip while text is
composed, for the wheel beside the open drawer, and for reloads. The unit tests
pass with them. The GUI checks above were made before these fixes, and their
new checks have yet to be run on this branch.

## How it was tested

An AI coding agent wrote the code and ran the checks, including the GUI
tests with synthetic events. No manual hardware test is claimed. Only macOS
with the WebGPU renderer was tested.
