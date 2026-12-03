---
tags:
  - status
---
# `unfocused_status_update_interval`

{{since('nightly')}}

Specifies the number of milliseconds that need to elapse between triggering the
[update-status](../window-events/update-status.md) and
[update-right-status](../window-events/update-right-status.md) hooks while the
window is not focused.

When unset (`nil`, the default), unfocused windows continue using
[status_update_interval](status_update_interval.md).

Setting a larger interval reduces background status-polling work when the
terminal is not in the foreground, while switching back to
`status_update_interval` immediately when the window regains focus:

```lua
config.status_update_interval = 1000
config.unfocused_status_update_interval = 5000
```
