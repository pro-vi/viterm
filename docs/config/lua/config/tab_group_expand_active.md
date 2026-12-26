---
tags:
  - tab_bar
---
# `tab_group_expand_active = false`

{{since('nightly')}}

When `true` and the fancy tab bar is in use, a folded tab group (set via
[window:set_tab_groups()](../window/set_tab_groups.md)) that holds the active
tab expands inline into a bounded window of local neighbor tabs instead of
staying collapsed as a single stacked item:

```lua
config.tab_group_expand_active = true
```

Small groups that fit inside the remaining horizontal budget show all of their
tabs inline inside the group capsule. Larger groups show a sliding window
centered on the active tab (shrinking smoothly from `±2` to `±1` to the active
tab alone as available width tightens) bracketed by collapsed overflow stubs for
the hidden tabs on each side (carrying the highest-priority hidden member's
title color, or a neutral group header cap at the left edge when only trailing
tabs are hidden). When not even the active tab alone fits in the width left
beside the other tabs, the group stays folded.

Clicking any inactive visible tab inside the expanded capsule activates it
directly, and stepping through tabs slides the neighbor window along with the
active tab. Clicking the active tab, a collapsed stub, the header cap, or the
capsule frame toggles the full tab group popup centered on the whole expanded
capsule; leaving the group folds it back into a stacked item. Clicking an
inactive folded group activates its most recently visited tab with the pane
focused so you can start typing immediately while the group expands inline.

With the default of `false`, active folded tab groups remain collapsed until
clicked or toggled with
[window:toggle_tab_group_popup()](../window/toggle_tab_group_popup.md).
