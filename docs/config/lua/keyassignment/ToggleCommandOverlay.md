# `ToggleCommandOverlay`

{{since('nightly')}}

Shows or hides a pane that runs a command over the whole tab area of the
current window. The argument is a `SpawnCommand` struct that is discussed in
more detail in the [SpawnCommand](../SpawnCommand.md) docs; its `domain` and
`position` fields are not used. When `cwd` is omitted, the command starts in
[default_cwd](../config/default_cwd.md) or the home directory, not in the
directory of the active pane.

The overlay belongs to no tab. While it is shown, the window draws it in place
of the active tab's panes and sends keyboard and mouse input to it; the tab bar
stays in place. The panes of every tab keep their size, so the programs in them
are not resized or redrawn when the overlay is shown or hidden, and they get no
focus events from it.

* The first use starts the command and shows the overlay.
* While the overlay is shown, the next use hides it. The command keeps running,
  and the next use shows it again as it is now.
* Activating any tab, by any means, hides the overlay. Activating the tab it
  covers shows that tab.
* The overlay's pane gets a focus-in event when it is shown in a focused window
  and a focus-out event when it is hidden, so a program that enables focus
  reporting can tell whether it is seen.
* When the command exits and [exit_behavior](../config/exit_behavior.md)
  closes its pane, the overlay closes, at the latest on the next use of the
  action, and the first use after it closed starts the command again. A pane
  that `exit_behavior` keeps open after its command ends stays as the overlay
  until `CloseCurrentPane` or `CloseCurrentTab` closes it.
* While the overlay is shown, `CloseCurrentPane` and `CloseCurrentTab` close the
  overlay and end its command, rather than act on the pane or tab it covers.
* Copy mode and search started while the overlay is shown act on the overlay.
  A prompt or overlay that belongs to the covered tab, such as a close
  confirmation or the launcher, is drawn over the overlay until it is done.
* A window has at most one overlay. While one is running, the action shows or
  hides it whatever command the action names.
* The command runs in the `local` domain of the GUI process, on the machine
  that shows the window, also when the window is attached to a remote
  multiplexer.
* Closing the window ends the command.

While the overlay is shown, `window:active_pane()` and the `pane` passed to
key assignment callbacks refer to the overlay's pane, and the tab bar draws no
tab as active: `format-tab-title` gets `is_active` false for every tab. The
window title still names the active tab, and the `panes` that
`format-window-title` and `format-tab-title` receive are the active tab's.
[window:is_command_overlay_shown()](../window/is_command_overlay_shown.md)
tells whether it is shown.
[command_overlay_tab](../config/command_overlay_tab.md) adds an item to the tab
bar that shows and hides it with a click.

```lua
config.keys = {
  -- CMD-0 shows or hides `htop` over the tabs of this window
  {
    key = '0',
    mods = 'CMD',
    action = wezterm.action.ToggleCommandOverlay {
      args = { 'htop' },
    },
  },
}
```
