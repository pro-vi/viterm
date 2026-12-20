# `window:show_picker(options)`

{{since('nightly')}}

Opens a centered floating modal picker over the window's panes (leaving the tab
bar visible and interactive), or replaces an already-open picker in place.

The picker keeps its opening pane, choices and Lua callback through a
configuration reload. Redrawing an open picker keeps the selected sub-item.
If the opening pane is gone or inactive when you choose an item or press a
bound key, the picker skips the callback. A delayed paste cannot edit a
replacement picker.

`options` is a table with the following fields:

* `action` - required. A callback created with `wezterm.action_callback(function(window, pane, result) ... end)`.
  When an item is chosen or a configured key binding fires, `result` is a table:
  * `key` - string name of the action (`"enter"`, or the `name` from `keys`)
  * `id` - the selected item's `id`, or `nil`
  * `sub_id` - when the row matched via one of its `sub_items`, that sub-item's `id`, or `nil`
  * `label` - the selected item's `label`, or `nil`
  * `query` - the current filter string
  * `index` - 1-based index of the selected item in `items`, or `nil`
* `items` - required. List of item tables:
  * `id` - optional string identifier returned in `result.id`
  * `label` - required display title
  * `search_text` - optional extra text searched during fuzzy filtering when `label` does not match (and as fallback after a `/` scope separator if `scope_text` is omitted); newline-separated lines are matched independently so entries never cross-match
  * `scope_text` - optional newline-separated text searched only after a `/` scope separator (never during plain queries without `/`)
  * `sub_items` - optional list of secondary matchable entries `{ id?, text, prefix?, prefix_color?, tag?, right_tag?, right_tag_color?, right?, footer_left? }`. A query matches a sub-item when each of its words matches either the sub-item's `text` or the item's `label` and at least one matches the `text`, so `myproject build` finds the `build` sub-item of `myproject`; the words that match the label are highlighted there too. When a query matches a sub-item, its matched characters are highlighted in the detail line (and inline on unselected rows), its fields replace the selected detail line and footer hints, and `result.sub_id` receives its `id`.
  * `tag`, `tag_color` - optional quiet inline label after `label`
  * `right_tag`, `right_tag_color` - optional right-aligned tag
  * `right_text` - optional right-aligned metadata text
  * `pips` - optional list of `{ color, height?, quiet? }` colored vertical indicator bars
  * `pips_overflow` - optional suffix string after `pips` (such as `"+1"`)
  * `pips_empty_dash` - boolean; draw a subtle horizontal dash in the pip track when `pips` is empty
  * `dimmed` - boolean; render the row with secondary colors
  * `header` - boolean; render an unselectable section heading
  * `detail_prefix`, `detail_prefix_color`, `detail_tag`, `detail_text`, `detail_text_color`, `detail_right_tag`, `detail_right_tag_color`, `detail_right` - optional detail line rendered only when the row is selected
  * `footer_left` - optional list of `{ key, label, color?, key_color? }` hints overriding `options.footer_left` while this row is selected
* `placeholder` - optional prompt placeholder string
* `prompt_right` - optional right-aligned prompt hint shown while the query is empty
* `breadcrumb`, `breadcrumb_color` - optional prefix shown before the prompt input
* `initial_query` - optional initial filter string
* `initial_selected_id` - optional item `id` to highlight initially
* `empty_text` - optional message shown when no items match the query
* `keys` - optional list of `{ key, mods?, name, keep_open? }` bindings. When `keep_open` is `true`, the modal stays open so the callback can call `window:show_picker(...)` again to update or drill into rows in place.
* `footer_left`, `footer_right` - optional lists of `{ key, label, color?, key_color? }` footer hints
* `style` - optional table controlling `shape` / `row_shape` (`"Rounded"`, `"Slant"`, `"Square"`), radii, width, `max_rows`, fonts (`title_font`, `prompt_font`, `meta_font` and sizes), colors, borders, `cursor_style` (`"Bar"` or `"Block"`), and pip geometry.

Matches are ranked: an exact `label`, then a `label` prefix, then a sub-item
match in which every query word starts a word, then fuzzy `label` matches, then
other fuzzy matches. Within each of these, rows where more query words are
whole words come first (`t1` ranks `t1` above `t14`), then rows the fuzzy
matcher scores higher; rows that still tie keep the order of `items`.

Built-in controls: type or paste (`Cmd+V`) to fuzzy-filter, `Tab` accepts a
prefix ghost completion, `Up`/`Down`/`Ctrl+P`/`Ctrl+N`/`PageUp`/`PageDown`
navigate skipping headers, `Enter` activates the selected row, and `Escape` or
clicking the dimmed backdrop closes the picker.

```lua
local wezterm = require 'wezterm'

window:show_picker {
  placeholder = 'Switch project…',
  items = {
    {
      id = 'repo-a',
      label = 'repo-a',
      right_text = '2 clones',
      pips = { { color = '#44DDB2' }, { color = '#C080FF' } },
      detail_prefix = '#4',
      detail_text = 'cargo test',
    },
  },
  keys = {
    { key = 'Enter', mods = 'SUPER', name = 'new_tab' },
  },
  action = wezterm.action_callback(function(win, pane, result)
    wezterm.log_info(result.key, result.id)
  end),
}
```
