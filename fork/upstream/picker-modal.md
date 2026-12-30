# gui: add stylable modal picker via `window:show_picker` and `window:close_picker`

`InputSelector` renders into a terminal cell grid overlay (`overlay/selector.rs`)
with fixed key handling: Enter or a pick letter emits one event and closes,
Escape emits no highlight context, headings cannot be unselectable, there is no
selected-row detail line, and an action cannot keep the picker open to replace
its rows in place.

This change adds `PickerModal` (`wezterm-gui/src/termwindow/picker.rs`), a
`box_model`-based centered floating modal exposed to Lua via
`window:show_picker(options)` and `window:close_picker()`:

- Draws a dimmed scrim over the panes while leaving the tab bar visible and
  clickable; clicking the scrim closes the modal and swallows the matching
  mouse release, and hovering modal items skips unnecessary tab-bar rebuilds.
- Supports configurable panel and row shapes (`Rounded`, `Slant`, `Square`),
  mixed fonts at explicit point sizes via `FontConfiguration::load_font_with_size`,
  colored vertical status pip bars, unselectable section headers, an expandable
  detail line on the selected row, and per-row footer hints.
- Performs fuzzy matching (exact > prefix > fuzzy label > `search_text`;
  within each, rows where more query words are whole words first, so `t1`
  ranks a `t1` row above a `t14` row), `/`-delimited scope filtering, inline prefix ghost completion on `Tab`,
  custom key bindings with optional `keep_open = true` so Lua can replace the
  picker in place (for multi-level drill-down or live row updates), and wheel
  scroll / row click interaction.
- Matches optional per-row `sub_items` (secondary entries, such as a
  project's open tabs), highlights their matched characters, and returns the
  matched entry as `sub_id`. A query's words may be split between a row's
  label and one sub-item (`myproject build`), and the words found in the
  label are highlighted there. Optional `scope_text` is searched only after
  a `/` separator.
- Adds `Modal::composed_text` and `Modal::unfocuses_pane` so multi-character
  IME commits and clipboard pastes (`PasteFrom`) land in the query instead of
  the underlying pane, while pane-mutating assignments are swallowed and the
  underlying pane renders unfocused.

Validation on the unit branch (`bb5d9d19a`, debug build):

- `cargo fmt --all -- --check`: clean.
- `cargo test -p wezterm-gui --bin wezterm-gui`: 26 passed, 0 failed (including
  8 new `termwindow::picker::tests` covering empty-query order preservation,
  exact/prefix/fuzzy/search_text ranking, `/` scope filtering, prefix ghost
  completion, header-skipping navigation, custom key/modifier matching, paste
  sanitization, and `PickerOptions` dynamic deserialization). The key-binding
  test caught a positional-modifier bug (`LEFT_ALT` stripped without setting
  `ALT`) before it was fixed.
- `cargo test -p wezterm-font`: 2 passed, 0 failed.
- Throwaway GUI smoke tests (`--config-file` with no plugins or domains) opened
  `window:show_picker` across `Rounded`, `Slant`, and `Square` styles, filtered
  queries, and drill-down headers with zero logged errors.

Validation on the unit branch at `639d07ea7` (debug build), after the
sub-item word splitting:

- `cargo fmt --all -- --check`: clean.
- `cargo test -p wezterm-gui --bin wezterm-gui -- --skip bench_shaping`: 28
  passed, 0 failed. The new test
  `query_words_may_split_between_label_and_sub_item_and_highlight_both` failed
  on the commit before the change (no label highlight for `uttr cc4`), and
  each of its other two assertions failed on a defect planted in a copy
  (negated words treated as plain words; a word not allowed to match only the
  label).

Validation on the unit branch at `f3b7a91f5` (debug build), after whole-word
ranking:

- `cargo fmt --all -- --check`: clean.
- `cargo test -p wezterm-gui --bin wezterm-gui -- --skip bench_shaping`: 29
  passed, 0 failed. The new test
  `whole_word_matches_rank_above_word_prefix_matches` failed on the commit
  before the change (`t1` ranked a `t14` row first), and on each of three
  defects planted in a copy (the sort ignoring whole words; an item's sub-item
  chosen without them; labels counting none).

The picker now keeps its loaded fonts when an arriving fallback font
invalidates layout. Discarding the font on each redraw also discarded its
pending fallback. A return symbol could stay a placeholder. A change of
configuration, DPI or scale still replaces the fonts.

At `3ff03bff2`, formatting and checking passed. The GUI test suite passed
31 tests, including a case where two window configurations share the same
generation. An AI agent wrote the change and the test.

An AI coding agent designed and implemented the Rust modal, unit tests, and
Lua docs, and ran the automated checks and throwaway GUI smoke runs. Visual
inspection of the rendered modal in a live window has not yet been performed
by hand. No upstream submission has been made.
