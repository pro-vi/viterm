# window:get_tab_bar_rows()

{{since('nightly')}}

Returns the number of fancy tab bar rows currently active for this mux window:
the value last set with [window:set_tab_bar_rows](set_tab_bar_rows.md), or
[tab_bar_rows](../config/tab_bar_rows.md) (at least `1`) when no per-window
override is set.

Unlike `window:tab_bar_fit().rows`, this is available even before the tab bar
has painted or when [tab_min_width](../config/tab_min_width.md) is not set.

```lua
local rows = window:get_tab_bar_rows()
window:set_right_status('ready', rows)
```

See also [window:set_tab_bar_rows](set_tab_bar_rows.md) and
[window:tab_bar_fit](tab_bar_fit.md).
