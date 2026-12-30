---
tags:
  - tab_bar
---
# `command_overlay_tab`

{{since('nightly')}}

When set to a [SpawnCommand](../SpawnCommand.md), the tab bar shows an item
before the tabs that shows and hides that command over the window's tabs, the
way [ToggleCommandOverlay](../keyassignment/ToggleCommandOverlay.md) does. The
item's title is the command's `label`; without one it is the command's `args`,
as the command palette shows them, and without either it is `Command overlay`.

The item is drawn like a tab: inactive while the overlay is hidden, and active
while it is shown, when no tab is drawn as active. A left click on it shows or
hides the overlay. A key bound to `ToggleCommandOverlay` shows and hides the
same overlay, whatever command it names: a window has one.

On macOS, a window whose overlay runs a command is not replaced by another
process while the overlay is shown, because its command would end. While it is
hidden and runs the command set here, the window can be replaced: the command
ends, and the item in the new window starts it again.

```lua
config.command_overlay_tab = {
  label = 'top',
  args = { 'top' },
}
config.keys = {
  {
    key = '0',
    mods = 'CMD',
    action = wezterm.action.ToggleCommandOverlay { args = { 'top' } },
  },
}
```
