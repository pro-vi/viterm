# tabbar: expand the active folded tab group inline around neighbors

When a folded tab group (`window:set_tab_groups`) holds the active tab, keeping
the group collapsed behind a single deck item hides its members until a floating
popup opens, while expanding a large group in full can crowd the tab bar or
force extra tab-bar rows and reflow terminal panes.

This change adds an opt-in `tab_group_expand_active` option (default `false`)
stacked on `unit/tab-group-popup-grid` (`5d4b4c3b7`, which itself sits on
`unit/tab-groups`; commits `de3a73949`, `4de5efe0b`, `b87e1940a` and `57cbdb7ea`
are `fixup!` commits to autosquash into `b482a0c14` before submission):

- **Bounded inline capsule (`config/src/config.rs`,
  `wezterm-gui/src/termwindow/render/fancy_tab_bar.rs`):** When
  `tab_group_expand_active = true` and the active tab belongs to a folded group,
  the fancy tab bar replaces that group's slot with a single framed inline
  capsule sized to the row's remaining width without growing row height.
  - Small groups (up to five tabs) expand every member inline without a leading
    header cap whenever space allows.
  - Larger groups slide a bounded neighbor window around the active tab
    (`±2` -> `±1` -> `0`) via `local_expand_window`, borrowing slots inward at
    the start and end edges so edge positions keep the same visible span.
  - The active radius is chosen from the worst-case width across each reachable
    window of the group's measured per-member widths and matching edge stubs
    (`plan_local_expand_radius`, `local_expand_worst_width`) so stepping across
    members keeps the radius invariant without letting one long outlier tab
    multiply across every visible slot.
  - When not even the active tab alone between its stubs fits the width
    left, the group stays folded (`plan_local_expand_radius` returns `None`)
    rather than draw a capsule that pushes the tabs after it past the
    window's edge.
- **Clickable overflow stubs and attention tinting (`wezterm-gui/src/tabbar.rs`,
  `wezterm-gui/src/termwindow/render/fancy_tab_bar.rs`):** Hidden tabs on each
  side collapse into `TabBarItem::TabGroupStub` chips (or a neutral
  `<label> ▾` header cap at the leading edge when only trailing tabs are
  hidden).
  - `format_stub_label` formats range indices, priority-ordered marks, and `+N`
    overflow, omitting the leading index range whenever displayed indexed marks
    already name every hidden tab in that range (so a single marked hidden tab
    renders `58✓ ▶` instead of `58 58✓ ▶`).
  - `pick_stub_tint_color` and `stub_surface_colors` tint each collapsed stub
    with the highest-priority marked hidden member's title background (falling
    back to the first tinted hidden member in range), honoring both
    `TitleBackgroundPaint::Fill` (tinted chip surface with contrast-lifted
    text) and `TitleBackgroundPaint::Text` (neutral chip surface with
    contrast-lifted tinted text), while keeping the leading header cap neutral.
- **Whole-capsule popup interaction (`wezterm-gui/src/termwindow/mod.rs`,
  `wezterm-gui/src/termwindow/mouseevent.rs`,
  `wezterm-gui/src/termwindow/tabgrouppopup.rs`):**
  - Clicking an inactive visible tab inside the expanded capsule activates it
    directly; clicking an inactive folded group activates its most recently
    active tab with the pane focused instead of opening an unfocused modal.
  - Left-clicking the active tab, either collapsed stub, the header cap, or the
    outer capsule frame toggles `TabGroupPopup` anchored to the union bounding
    box of the whole expanded capsule (`find_group_popup_anchor`) and
    pre-scrolled to `Top`, `Bottom`, or `Active` (`PopupInitialScroll`,
    `resolve_scroll_row`), keeping the popup open through the mouse-press
    dismiss guard so a second click on the active tab closes cleanly.
- **Documentation (`docs/config/lua/config/tab_group_expand_active.md`):**
  Documents `tab_group_expand_active`, the inline sliding window and stub
  tinting behavior, and whole-capsule click semantics.

Validation on `unit/tab-group-local-expand` (`4de5efe0b`, based on `5d4b4c3b7`,
debug build on macOS):

- `cargo fmt --all -- --check`: clean.
- `cargo test -p config --lib`: 10 passed, 0 failed
  (`tab_group_expand_active_defaults_false_and_parses_true`).
- `cargo test -p wezterm-gui --bin wezterm-gui -- --skip bench_shaping`:
  65 passed, 0 failed (7 new tests covering sliding-window centering and edge
  borrowing, stub mark formatting and deduplication, `Top`/`Bottom`/`Active`
  initial popup scroll, stub/active-tab press keeping the popup open,
  `All` -> `Radius(2)` -> `Radius(1)` -> `Radius(0)` budget scaling,
  whole-capsule union anchor computation, and stub tinting across `Fill` and
  `Text` modes).
- Failing controls: planting 7 targeted defects (dropping edge borrowing,
  `Bottom` initial scroll, `Radius(1)` fallback, mark deduplication, no-cap
  `All` width accounting, union anchor calculation, and mark-priority lookup in
  `pick_stub_tint_color`) each failed their corresponding unit test assertion.
- For `b87e1940a`, on the unit branch: `cargo fmt --all -- --check` clean;
  `cargo test -p wezterm-gui --bin wezterm-gui -- --skip bench_shaping`:
  65 passed. `plan_local_expand_radius_scales_down_from_all_to_radius_zero`
  expects `None` below the narrowest capsule and fails when `Radius(0)` is
  returned unconditionally, as it was before; it had asserted `Radius(0)` at a
  budget `Radius(0)` does not fit.
- For `57cbdb7ea`, on the unit branch: `cargo fmt --all -- --check` clean;
  `cargo test -p wezterm-gui --bin wezterm-gui -- --skip bench_shaping --test-threads=1`:
  66 passed (default parallel threads hit an unrelated CoreText SIGSEGV in
  `shapecache::test::ligatures_*`). New test
  `local_expand_worst_width_sums_each_window_and_edge_stubs` verifies per-window
  member sums, leading-cap and right-edge stub matching, small-group `All`, and
  negative slant gaps; planting `visible * max_member` (`1264.0 != 640.0`) and
  always charging both stubs on edges (`744.0 != 640.0`) each fail it.
- Throwaway WebGpu GUI captures (`--config-file` with no plugins or unix
  domains, zero logged errors across all 6 configs) on the unit-branch debug
  binary verified:
  - 3-tab active group expands all 3 members inside the framed capsule with no
    header cap.
  - 14-tab active group in the middle expands a `±2` sliding window bracketed
    by tinted left (`◀ gbg 2–6`) and right (`12–15 ▶`) stubs.
  - 14-tab active group at the leading edge borrows neighbor slots forward with
    a neutral `gbg ▾` header cap and a tinted right stub (`7–15 ▶`).
  - `window:toggle_tab_group_popup()` opens the 3-column grid popup with its
    panel and pointer triangle centered over the entire expanded capsule.
  - A right-status-constrained 3-tab active group drops to `Radius(0)`
    (single-tab left stub, active tab, single-tab right stub) with crimson left
    and green right stub fills under `TitleBackgroundPaint::Fill`, and neutral
    fills with contrast-lifted crimson and mint stub text under
    `TitleBackgroundPaint::Text`.

Windows and Linux have not been tested locally.

An AI coding agent designed and implemented the Rust changes, unit tests, and
Lua documentation, and ran the automated test suite and throwaway macOS WebGpu
captures. The repository owner tested the feature interactively by hand in a
live macOS WebGpu session on the integrated fork build (stepping through
expanded group neighbors, confirming stub mark deduplication and stub attention
tinting, and clicking the active tab and capsule to toggle the centered group
popup). No upstream submission has been made.
