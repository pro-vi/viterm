# window:tab_bar_fit()

{{since('nightly')}}

Returns how the fancy tab bar last fitted its tabs into its rows. The value is
`nil` when [tab_min_width](../config/tab_min_width.md) is not set or the fancy
tab bar is not in use. It is also `nil` until the tab bar is first drawn, and,
after a change to the number of tabs, the row count, the window's size, state
or DPI, the font size, the workspace or the configuration, until the tab bar is
drawn again. Otherwise it is a table with these fields:

* `rows` - the number of rows the tab bar has now
* `rows_min` - the fewest rows that hold every tab with long titles cut to
  `tab_min_width`, or `nil` when that would take more than 8 rows
* `rows_full` - the fewest rows that hold every tab with every title in full,
  or `nil` when that would take more than 8 rows
* `title_width` - the number of cells that long titles are cut to now
* `tabs_per_row` - an array with the number of items on each row, top row
  first; a tab group drawn as one item (see
  [set_tab_groups](set_tab_groups.md)) counts as one

When the painted fit changes in `rows`, `rows_min`, or item count (or becomes
available after `nil`), the window schedules an immediate `update-status` event so
a handler can adjust rows right away via
[window:set_tab_bar_rows](set_tab_bar_rows.md) without waiting for
`status_update_interval`. A handler should change nothing when the value is
`nil`: resizing or reconfiguring the window makes the value `nil` again, so a
handler that does it in answer to `nil` can repeat forever.

This example uses the fewest rows that hold every tab whenever the number of
tabs changes:

```lua
local wezterm = require 'wezterm'
local config = wezterm.config_builder()

config.tab_min_width = 12
config.tab_bar_status_width = 30

local last_count = {}

wezterm.on('update-status', function(window, pane)
  local fit = window:tab_bar_fit()
  local count = #window:mux_window():tabs()
  local id = window:window_id()
  if not fit or not fit.rows_min or last_count[id] == count then
    return
  end
  last_count[id] = count
  if fit.rows ~= fit.rows_min then
    window:set_tab_bar_rows(fit.rows_min)
  end
end)

return config
```

See also [window:set_tab_bar_rows](set_tab_bar_rows.md) and
[window:get_tab_bar_rows](get_tab_bar_rows.md).
