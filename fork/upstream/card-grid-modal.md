# gui: add 2D paginated card-grid modal via `window:show_card_grid` and `window:close_card_grid`

`PickerModal` (`window:show_picker`) is a 1D inline-typing list modal with one
primary action per row. Representing a spatial workspace gallery with
uniform-height cards, wrapped tag/folder chips, per-card secondary action
buttons, header actions, a hint-first mode separate from `/`-triggered fuzzy
filtering, and a bottom dock strip calls for a distinct 2D modal rather than
overloading the 1D list state machine.

This change adds `CardGridModal` (`wezterm-gui/src/termwindow/card_grid.rs`),
exposed to Lua via `window:show_card_grid(options)` and
`window:close_card_grid()`:

- Draws a dimmed scrim over the panes while leaving the tab bar visible and
  clickable; clicking the scrim or an interactive item that closes the modal
  swallows the matching mouse release so it cannot leak to the pane underneath,
  and hovering modal items skips unnecessary tab-bar rebuilds.
- Keeps resolved modal fonts cached across redraws keyed by
  `(dpi, config_generation)` so interactive typing and selection changes do not
  call `load_font_with_size` or bust the glyph atlas on every keystroke.
- Lays out uniform-height cards across 1–3 columns (`<= 6` per page by
  default) with explicit DPI-scaled coordinates, wrapped chip pills with
  optional status dots and overflow indicator, per-card secondary action
  buttons pushed above the card shell in z-order so clicks hit only the button,
  header actions, an inline `/` filter input, page navigation, and a bottom
  dock strip.
- Separates default hint mode (single-key activation for visible cards, the
  selected card's action, header actions, and dock items) from `/` filter mode
  (fuzzy matching via `nucleo_matcher` over card title, subtitle, chip labels,
  and `search_text`, suppressing bare-key hints while typing). `Escape` clears
  the filter back to hint mode; a second `Escape` closes the modal.
- Supports `allow_empty_submit`, clipboard paste (`PasteFrom`), IME
  `composed_text`, `unfocuses_pane`, custom `keys` bindings with `keep_open`,
  and passes `SwitchToWorkspace` through `perform_assignment`.
- Supports a flush `LeftEdge` anchor and single-column `List` drawer layout
  alongside the centered 2D card grid, with de-boxed rows, theme-native
  selection shells (`Rounded`, `Slant`, `Square`, left-bar, or inverted),
  section dividers, per-segment attention counters, `inline_tag`, `detail_line`,
  `hidden` key-only header actions, `is_toggle` + `hidden_when_unfiltered` fold
  rows (hidden in hint mode, surfaced when filtering via `/`), `keep_open` on
  cards, and pixel-measured text truncation for proportional fonts.
- Reuses `PickerModal`'s panel, rect/text/poly, truncation, and word deletion
  helpers at `pub(super)` visibility.

Validation on `unit/card-grid-modal` (`cb52ee33d`):

- `cargo fmt --all -- --check`: clean.
- `cargo test -p wezterm-gui -- --skip bench_shaping`: 34 passed, 0 failed
  (including 7 `card_grid` tests covering action validation, hint-mode dispatch
  across cards/actions/header/dock, `/` filter mode hint suppression and
  two-stage `Escape`, `nucleo_matcher` filtering across title/chips/detail/
  `search_text` + `empty_submit`, folded-card hiding when unfiltered and
  surfacing when filtering, 2D navigation and pagination clamping, and clipboard
  paste sanitization; plus 10 `picker` tests).

An AI coding agent implemented the modal, unit tests, and Lua docs, and ran the
automated checks. No upstream submission has been made.
