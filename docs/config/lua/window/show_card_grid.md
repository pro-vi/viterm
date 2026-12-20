# `window:show_card_grid(options)`

{{since('nightly')}}

Opens a centered 2D paginated card-grid modal over the window's panes (leaving
the tab bar visible and interactive), or replaces an already-open card grid in
place.

An open grid keeps its original Lua callback, pane, card order and filter
through a configuration reload. Its page follows the selected card when
the layout changes. The grid skips an action if its opening pane is gone or
inactive when you trigger it. A delayed paste cannot edit a replacement grid.

`options` is a table with the following fields:

* `action` - required. A callback created with `wezterm.action_callback(function(window, pane, result) ... end)`.
  When a card, card action, header action, dock item, empty submit, or custom key binding fires, `result` is a table:
  * `kind` - `"card"`, `"card_action"`, `"header_action"`, `"dock_item"`, `"empty_submit"`, or `"key"`
  * `id` - the triggered card, header action, or dock item `id`, or `nil`
  * `action_id` - for `"card_action"`, the card's `action_id`; for `"key"`, the binding's `name`; otherwise `nil`
  * `query` - the current filter string
  * `index` - 1-based index of the triggered item, or `nil`
* `title`, `subtitle` - optional header title and metadata text
* `filter_placeholder` - optional placeholder text inside the inline `/` filter box
* `empty_text` - optional message shown when no cards match the filter query
* `initial_query` - optional initial filter string (activates filter mode when non-empty)
* `initial_filter_active` - optional boolean to open directly in filter mode
* `initial_selected_id` - optional card `id` to highlight initially
* `allow_empty_submit` - optional boolean; when `true`, pressing `Enter` with zero matching cards and a non-empty query emits `kind = "empty_submit"`
* `dock_title` - optional label for the bottom dock strip
* `cards` - list of card tables `{ id, title, subtitle?, inline_tag?, detail_line?, section?, hint?, state_label?, state_bg_color?, state_fg_color?, meta?, accent_color?, dimmed?, is_toggle?, hidden_when_unfiltered?, keep_open?, attention_segments?, chips?, chips_overflow?, footer?, footer_color?, action_label?, action_id?, action_hint?, action_keep_open?, search_text? }`
  * `attention_segments` - optional list of `{ text, color? }` rendered in `List` layout
  * `chips` - optional list of `{ label, dot_color?, accent?, accent_color? }`
* `header_actions` - optional list of `{ id, label, hint?, keep_open?, hidden? }`
* `dock_items` - optional list of `{ id, title, hint?, status_label?, status_color?, meta?, footer?, footer_color?, dimmed? }`
* `keys` - optional list of `{ key, mods?, name, keep_open? }` custom bindings
* `footer_left`, `footer_right` - optional lists of `{ key, label, color?, key_color? }` hints
* `style` - optional table controlling `anchor` (`"Center"` | `"LeftEdge"`), `layout` (`"Grid"` | `"List"`), `shape` / `card_shape` (`"Rounded"`, `"Slant"`, `"Square"`), radii, `max_width`, `max_cards_per_page`, `columns`, `card_height`, `row_padding_x`, `row_gap`, `title_uppercase`, `prompt_icon`, `selected_prefix`, `selected_left_border_*`, `row_divider_color`, `hint_plain`, `hint_bracket_keys`, `footer_bracket_keys`, fonts, and colors.

Built-in controls: in default hint mode, single-character hints activate cards,
selected card actions, header actions, or dock items immediately; `/` enters
filter mode (suppressing hints while typing); `Escape` clears the filter back to
hint mode, and a second `Escape` (or clicking the dimmed backdrop) closes the
modal. Arrow keys, `Tab`/`Shift+Tab`, `[`/`]`, and `PageUp`/`PageDown` navigate
cards and pages.
