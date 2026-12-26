# `ToggleCommandDrawer`

{{since('nightly')}}

Shows a pane that runs a command over the left columns of the window's tab
area, or hides it if it is shown.

The drawer's pane belongs to no tab. While it is shown it has the keyboard,
and the active tab's panes stay visible beside it. They are covered, not
resized, so showing and hiding the drawer changes nothing for the programs in
them. Hiding it leaves its command running, and the next use shows the same
program again.

It takes these parameters:

* `command` - a [SpawnCommand](../SpawnCommand.md). It runs in the GUI's own
  `local` domain, so on the machine that shows the window.
* `cols` - how many columns to cover. The default is `40`.

```lua
local wezterm = require 'wezterm'

return {
  keys = {
    {
      key = 's',
      mods = 'CMD',
      action = wezterm.action.ToggleCommandDrawer {
        command = { args = { 'htop' } },
        cols = 50,
      },
    },
  },
}
```

The drawer stays shown when another tab is activated, which suits a program
that shows something about the current tab. It is hidden by the next use of
the action and by a mouse press on the tab beside it; that press does nothing
else. [ToggleCommandOverlay](ToggleCommandOverlay.md) hides it too.

[CloseCurrentPane](CloseCurrentPane.md) and
[CloseCurrentTab](CloseCurrentTab.md) close the drawer while it has the
keyboard, which ends its command. The drawer also closes when its command
ends, and the next use starts the command again.

The [user-var-changed](../window-events/user-var-changed.md) event fires for
the drawer's pane, so its program can ask the window for something, such as to
be hidden:

```lua
wezterm.on('user-var-changed', function(window, pane, name, value)
  if name == 'drawer' and window:is_command_drawer_shown() then
    window:perform_action(toggle_drawer, pane)
  end
end)
```

Set [command_drawer_strip](../config/command_drawer_strip.md) to keep the
drawer's program in view in a narrow strip while the drawer is closed.

See also [window:is_command_drawer_shown()](../window/is_command_drawer_shown.md).
