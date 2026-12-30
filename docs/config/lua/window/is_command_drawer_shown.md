# window:is_command_drawer_shown()

{{since('nightly')}}

Returns `true` if the window is showing the drawer started by
[ToggleCommandDrawer](../keyassignment/ToggleCommandDrawer.md), and `false`
if it has none or the drawer is hidden.

This example shows the drawer's state in the left status area:

```lua
local wezterm = require 'wezterm'

wezterm.on('update-status', function(window, pane)
  window:set_left_status(window:is_command_drawer_shown() and ' 0 ' or '')
end)

return {}
```

In the strip of [command_drawer_strip](../config/command_drawer_strip.md) the
drawer counts as hidden.
