# window:set_tab_bar_rows(ROWS)

{{since('nightly')}}

Sets the number of rows the fancy tab bar uses for this mux window without
reloading the Lua configuration. `ROWS` must be a positive integer, or `nil` to
clear the per-window override and return to
[tab_bar_rows](../config/tab_bar_rows.md).

Overrides are cached per mux window until that mux window closes, so switching
workspaces in the same GUI window restores each workspace's row count and
resizes its panes on the first frame without waiting for `update-status` or
calling [window:set_config_overrides](set_config_overrides.md). Calling it
again with the row count already in effect does not resize or redraw the
window.

```lua
wezterm.on('update-status', function(window)
  local fit = window:tab_bar_fit()
  if fit and fit.rows_min and fit.rows ~= fit.rows_min then
    window:set_tab_bar_rows(fit.rows_min)
  end
end)
```

See also [window:get_tab_bar_rows](get_tab_bar_rows.md) and
[window:tab_bar_fit](tab_bar_fit.md).
