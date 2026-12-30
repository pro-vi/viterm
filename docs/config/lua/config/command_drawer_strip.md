---
tags:
  - appearance
---
# `command_drawer_strip`

{{since('nightly')}}

Keeps the drawer that
[ToggleCommandDrawer](../keyassignment/ToggleCommandDrawer.md) shows in view
while it is closed, in a narrow strip at the left edge of the window.

When this is set, the window keeps that many columns free beside the tab area,
and the width of the left [window_padding](window_padding.md) once more, on
every tab. The drawer's command starts with the window. While the drawer is
closed its pane is as wide as the strip and is drawn there, without the
keyboard. `ToggleCommandDrawer` widens it to the drawer's `cols`, over the strip
and the tab, and gives it the keyboard; closing the drawer returns it to the
strip. It is one pane and one program throughout, which learns of the change
from its terminal's size. The panes of the tabs keep their size.

With `slide_ms`, the drawer's right edge moves from one width to the other in
that time, softly at both ends. Its terminal is resized on the way to the
columns that fit, for the first time as soon as the slide begins, so a program
can move what it shows along with the edge. The keyboard changes hands at once,
at the beginning of the slide.

It takes these parameters:

* `command` - a [SpawnCommand](../SpawnCommand.md). It runs in the GUI's own
  `local` domain, so on the machine that shows the window.
* `cols` - how many columns the strip has. The default is `5`.
* `slide_ms` - how many milliseconds the drawer takes to slide open from the
  strip, and shut to it. The default is `0`, which changes its width at once.

While this command runs, `ToggleCommandDrawer` shows it, whatever `command` the
key asks for, so give both the same one.

```lua
local wezterm = require 'wezterm'
local command = { args = { 'my-tab-list' } }

return {
  command_drawer_strip = { command = command, cols = 5 },
  keys = {
    {
      key = 's',
      mods = 'CMD',
      action = wezterm.action.ToggleCommandDrawer {
        command = command,
        cols = 40,
      },
    },
  },
}
```

A mouse press on the strip goes to its program, and the keyboard stays with the
tab. The strip stays in view beside a
[ToggleCommandOverlay](../keyassignment/ToggleCommandOverlay.md) overlay.

The command's environment has `WEZTERM_WINDOW`, the id of its window as
[window:window_id()](../window/window_id.md) reports it. The command is started
again when the window changes to another workspace.

If the command cannot be started, or ends and its pane closes, the strip stays
empty, and the next `ToggleCommandDrawer` or a reload of the configuration
starts it again. If [exit_behavior](exit_behavior.md) keeps the pane, the strip
keeps showing it: open the drawer and close it with
[CloseCurrentPane](../keyassignment/CloseCurrentPane.md).

A reload that changes or removes `command` while the drawer is closed ends the
old one.

The default is no strip.
