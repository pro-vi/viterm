# window:tab_group_last_active(tab_index)

{{since('nightly')}}

Returns the 0-based index of the most recently active tab in the folded tab
group (see [set_tab_groups](set_tab_groups.md)) that holds `tab_index`, or
`tab_index` itself when that tab is not in a folded group. If no tab in the
group has been activated in this window yet, returns the group's first tab
index.

```lua
local target = window:tab_group_last_active(index)
window:perform_action(wezterm.action.ActivateTab(target), pane)
```
