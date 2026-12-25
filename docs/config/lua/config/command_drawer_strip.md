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
on every tab. The drawer's command starts with the window. While the drawer is
closed its pane is as wide as the strip and is drawn there, without the
keyboard. `ToggleCommandDrawer` widens it to the drawer's `cols`, over the strip
and the tab, and gives it the keyboard; closing the drawer returns it to the
strip. It is one pane and one program throughout, which learns of the change
from its terminal's size. The panes of the tabs keep their size.

It takes these parameters:

* `command` - a [SpawnCommand](../SpawnCommand.md). It runs in the GUI's own
  `local` domain, so on the machine that shows the window.
* `cols` - how many columns the strip has. The default is `5`.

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

If the command ends, the strip stays empty, and the next `ToggleCommandDrawer`
or a reload of the configuration starts it again.

The default is no strip.
