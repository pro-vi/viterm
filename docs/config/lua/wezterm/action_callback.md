---
title: wezterm.action_callback
tags:
 - keys
 - event
---

# `wezterm.action_callback(callback)`

{{since('20211204-082213-a66c61ee9')}}

This function is a helper to register a custom event and return an action triggering it.

An open `InputSelector`, `PromptInputLine` or `Confirmation` keeps its
original callback across configuration reloads. The callback can open
another prompt using the same Lua state. A new key binding uses the new
configuration. If the original pane is no longer active when the dialog
finishes, the callback is skipped.

An action supplied in `keys`, `key_tables` or `mouse_bindings` through
`window:set_config_overrides()` runs in the Lua state that supplied it.
Reading back the overrides and changing an unrelated option keeps those
actions bound to that state. Bindings created when the configuration
file is re-evaluated use the state of that evaluation. Clearing the
overrides with an empty table also re-evaluates the file.

Replacing a tab-wide dialog discards its unfinished result. The replacement
receives the pane it uncovers.

It is helpful to write custom key bindings directly, without having to declare
the event and use it in a different place.

The implementation is essentially the same as:
```lua
function wezterm.action_callback(callback)
  local event_id = '...' -- the function generates a unique event id
  wezterm.on(event_id, callback)
  return wezterm.action.EmitEvent(event_id)
end
```

See [wezterm.on](./on.md) and [wezterm.action](./action.md) for more info on what you can do with these.


## Usage

```lua
local wezterm = require 'wezterm'

return {
  keys = {
    {
      mods = 'CTRL|SHIFT',
      key = 'i',
      action = wezterm.action_callback(function(win, pane)
        wezterm.log_info 'Hello from callback!'
        wezterm.log_info(
          'WindowID:',
          win:window_id(),
          'PaneID:',
          pane:pane_id()
        )
      end),
    },
  },
}
```
