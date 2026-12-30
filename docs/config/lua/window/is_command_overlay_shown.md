# window:is_command_overlay_shown()

{{since('nightly')}}

Returns `true` if the window is showing the overlay started by
[ToggleCommandOverlay](../keyassignment/ToggleCommandOverlay.md), and `false`
if it has none or the overlay is hidden.

This example shows the overlay's state in the left status area:

```lua
local wezterm = require 'wezterm'

wezterm.on('update-status', function(window, pane)
  window:set_left_status(window:is_command_overlay_shown() and ' 0 ' or '')
end)

return {}
```
