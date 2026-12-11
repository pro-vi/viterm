---
tags:
  - tab_bar
---
# `command_overlay_tab`

{{since('nightly')}}

When set to a [SpawnCommand](../SpawnCommand.md), the tab bar shows an item
before the tabs that shows and hides that command over the window's tabs, the
way [ToggleCommandOverlay](../keyassignment/ToggleCommandOverlay.md) does. The
command's `label` is the item's title.

The item is drawn like a tab: inactive while the overlay is hidden, active
while it is shown, when no tab is drawn as active. A left click on it shows or
hides the overlay. A key bound to `ToggleCommandOverlay` with the same command
acts on the same overlay.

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
