# Backlog

Units that have no branch yet. `PATCHES.md` holds every unit that has one; an
entry leaves this file at the moment `git switch -c unit/<slug>` is run. The
entries the plan of 2026-09-06 proposed keep its relative order, minus
`mux-socket-buffers`, which has a branch and so lives in `PATCHES.md`.
That plan's `tab-order-over-protocol` has a branch now and lives in
`PATCHES.md`. `picker-modal` now has a branch (`unit/picker-modal`) and lives in
`PATCHES.md`. `flash-message` and `mux-push-queue-bound` came later and have no place in that order yet. Deferred units are decided against
for the current topology, not retired; they return if the need does. The
`notes:` lines name investigation notes in `.inbox/`, which is local to this
machine and not part of this repo.

## Open

`pr-7763-focus-storm` was absorbed by `unit/pr-7871-focus-storm` (carried #7871, not #7763 `44a8f93`).

### `pane-shader-load-off-first-frame`

- side: gui
- state: proposed
- needs: a decision that about a second at the first window start after each shader edit or engine install is worth a change to window creation
- why: built on `unit/glsl-pane-shader`. `load_pane_shader` compiles the GLSL pane shader and builds its pipeline during window creation, before the first frame. On 2026-12-12, on an M5 Max, Metal took about 0.2 s to compile the lantern shader's MSL and 0.8 s to build its pipeline when uncached, and about 0 once cached. Drawing the first frames without the pane shader and swapping it in when its pipeline is ready would remove that wait. Slow frames once the window is up were not the rule on that Mac: its GUI logs of 2026-12-11 and 12-12 hold 19 pane shader loads (starts and reloads), and one, a start 9 s after an engine install, was followed within a minute by a burst of slow repaints (708, 100 and 122 ms, 16 s in); the nine frames of 120 to 300 ms that a virtual machine showed in the first 1.5 s of effects did not repeat. The logs do not say when the first effects ran after each load. The virtual machine's figure predates a finding of 2026-12-14, that a log written beside a config reloads the config at every line; whether its harness did so was not checked
- notes: `2026-12-12-pane-shader-follow-ups.md`

### `pane-shader-composing-commit`

- side: gui
- state: proposed
- needs: the commit effect shown for a cancelled composition being judged wrong by eye; it is a question of how the effect should look
- why: built on `unit/glsl-pane-shader`. `wezterm_time_composing` is renewed when a composition starts, changes or ends, so a shader cannot tell committed text from cancelled text, and a cursor shader that morphs the composing box into the cursor plays that for a cancel too. What reaches the window differs. In a macOS 26.6.2 virtual machine on 2026-12-14, with Simplified Pinyin and engine `20261212-043040-4dc63606`, a commit was one `insertText`, and Escape sent no call at all: the key-down code in `window/src/os/macos/window.rs` cleared its own copy of the marked text. A uniform such as `wezterm_composing_committed`, set when a composed key event ends the composition, would carry the difference
- notes: `2026-12-12-pane-shader-follow-ups.md`

### `pane-shader-text-updates`

- side: gui
- state: proposed
- needs: an experiment on `unit/glsl-pane-shader` to distinguish new text from repainting or moving existing text.
- why: With the cursor hidden, a program can stream text without moving a visible cursor. At `9510e11e`, `wezterm-gui/src/termwindow/shadertoy.rs` sets `iCursorVisible` to zero and retains the last cursor positions. The shader gets the current pane texture but no indication of which cells received text.
- test: In a throwaway pane, hide the cursor, append a word in chunks, then replace a character in place. Check whether the renderer can report just the changed cells and their timing without sending text to the shader. Repaint the same frame, scroll through existing rows, then scroll back. None of those actions should report new text. Repeat with the cursor visible to check that cursor effects still work.

### `composed-text-caret`

- side: gui
- state: proposed
- needs: a caret inside composed text being chosen as how composing should look
- why: Composed text is drawn as one box with no caret, and `set_marked_text_selected_range_replacement_range` in `window/src/os/macos/window.rs` uses the selected range only in a trace line. Measured in a macOS 26.6.2 virtual machine on 2026-12-14 (Simplified Pinyin, 51 `setMarkedText` calls in two runs, engine `20261212-043040-4dc63606`): the selected range is always an empty caret `{location, 0}` in UTF-16 units, at the end while typing, back one syllable for each Left and forward one letter for each Right, with one call per arrow press; the marked text holds the spaces the input method puts between syllables (`zhong guo ren`). So the caret's place is known from the selected range alone. Not captured: the attributed string's attributes, which mark the active clause, and any other input method. An estimate of 2026-12-11 put the engine change at 140 to 250 lines
- notes: `2026-12-12-pane-shader-follow-ups.md`

### `webgpu-draw-error-dropped`

- side: gui
- state: proposed
- needs: a log line that shows `get_current_texture()` failing on a real window; whether it ever does has not been seen
- why: `paint_impl` in `wezterm-gui/src/termwindow/render/paint.rs` calls `self.call_draw(frame).ok()`, and `do_paint_webgpu_impl` returns `Ok(true)` whatever happened, so the retry that `do_paint_webgpu` holds for `SurfaceError::Lost` and `SurfaceError::Outdated` cannot run, and a frame whose surface texture could not be had is dropped without a log line. Read in upstream's code at `cab251610` on 2026-12-14, not run. No wezterm/wezterm issue or pull request was found (searched 2026-12-14 for `call_draw SurfaceError`)
- notes: `2026-12-12-pane-shader-follow-ups.md`

### `marked-range-utf16`

- side: gui
- state: proposed
- needs: a fault a person can see; so far the wrong range shows only in a trace
- why: `marked_range` in `window/src/os/macos/window.rs` answers `NSRange::new(0, inner.ime_text.len())`, a count of UTF-8 bytes, where `NSTextInputClient` counts UTF-16 units. In a macOS 26.6.2 virtual machine on 2026-12-14, once Space had turned part of a pinyin composition into `在` (marked text `在hong guo ren`, 13 units and 15 bytes), the input method asked `firstRectForCharacterRange {12,3}`, past the end of the text. No wezterm/wezterm issue or pull request covers it (searched 2026-12-14 for `marked_range`, `markedRange` and `firstRectForCharacterRange`)
- notes: `2026-12-12-pane-shader-follow-ups.md`

### `tab-bar-title-memo`

Named `tabbar-title-memo` until 2026-10-02; plans written before then use that name.

- side: gui
- state: proposed
- needs: a measurement of the rebuild cost left once `title-update-coalesce` runs, to show whether memoizing is still worth its complexity
- why: Marshal-once is `pr-8131-tabbar-lua-once`; one config conversion per rebuild is `tab-bar-config-once`; one rebuild per burst of title notifications is `title-update-coalesce`, which also covers the OSC 0 double alert. Remaining: memoize each tab title on its inputs, so a title change in one pane does not run `format-tab-title` for every tab, and convert the config once per config generation rather than once per rebuild. On 2026-10-17 an engine with the first two still spent 26 to 28 ms per rebuild of 41 tabs, so the remaining benefit is real but unmeasured until the coalesce unit has run
- measured 2026-12-24, with `title-update-coalesce` running: in a window with 134 tabs 62% of a title callback was the plugin's own walk over all tabs, once for every tab (71.0 us with it, 27.1 us without). The plugin now walks once per rebuild, and in seven focused blocks at about 140 tabs a rebuild took 50% less window time. What memoizing in the engine would still save: 4.7 ms of window time per second at 159 tabs, 0.5% of the thread, and 0.04 ms on an average key. Too little for a unit unless the callback grows again
- notes: `2026-09-07-tab-title-rebuild-config-conversion-cost.md`, `2026-09-07-osc0-double-alert-no-title-coalescing.md`

### `server-zoomed-tab-size`

- side: server
- state: proposed
- needs: a mux restart to take effect, which ends every session; plan `docs/plans/2026-10-02-001-fix-client-size-authority-plan.md` covers the client side without one
- why: `rebuild_splits_sizes_from_contained_panes` returns early for a zoomed tab, so after a zoomed pane is resized the server's tab size and split data stay at their pre-zoom values and `PaneNode::root_size()` keeps reporting them. A GUI that attaches takes that stale size, and `wezterm cli list` shows it. Reproduced 2026-10-02: 4 of 4 zoomed panes stayed at their zoom-time 120x30 in a throwaway harness, with and without `unit/tabresized-on-change`; live tabs held zoomed panes at 156x44, 173x44 and 80x24 in a 173x43 window
- notes: none; the harness is `fork/resize-harness/` once U2 of that plan lands

### `split-pixel-size-on-zero-delta`

- side: gui
- state: proposed
- needs: a decision on whether a resize that changes the pixels per cell, and leaves a split's cell counts as they were, should refresh the pixel and dpi sizes below that split
- why: `adjust_x_size` and `adjust_y_size` return at once for a zero cell delta, so a split whose cell count does not change keeps the pixel sizes and dpi it had, though the window's pixels per cell changed. Probe 2026-10-04: a split 5 columns wide (two panes of 2) beside a 94-column pane, resized from 100 to 102 columns at 20 pixels per column instead of 10. On `resync-no-resize-echo` one of the two small panes kept 20 pixels where 40 was expected; with `split-resize-keeps-ratio` both do, because a small split's share now often rounds to the same cell count while the window grows. Found by a code review of that unit
- notes: none

### `cli-adjust-pane-size-not-shown`

- side: gui
- state: proposed
- needs: a harness scenario that runs `wezterm cli adjust-pane-size` against the server and reads the GUI's `list`, to show whether it is real
- why: by reading the code, 2026-10-04, not run: `Pdu::AdjustPaneSize` changes the server's tab (`wezterm-mux-server-impl/src/sessionhandler.rs`), the server announces `TabResized`, and the GUI re-reads the tree. Since `resync-no-resize-echo`, `sync_with_pane_tree` keeps the GUI's own sizes when the same panes are split the same way, so the change would not show, and the GUI's next resize would send its sizes back over it. Upstream replaces the GUI's tree with the server's on every re-read (`upstream/main`, `Tab::sync_with_pane_tree`), so there it shows. The plan's requirement R5 lists a split, spawn, close and zoom made outside the GUI, not a size change
- notes: none

### `uservars-replay-on-attach`

- side: protocol
- state: proposed
- needs: GUI and mux server built from the same commit
- why: A `ClientPane` starts with an empty `user_vars` map and learns only from live `Alert::SetUserVar`, so state carried in user vars is missing after every GUI relaunch. Send each pane's current vars when a client attaches it
- notes: `2026-09-06-viterm-freeze-fork-plan.md`

### `vertical-tabs`

- side: gui
- state: proposed
- needs: A choice between upstream PRs #7574 (17 files) and #7679 (10 files). The plan expects a conflict with `tabbar-title-memo` in `tabbar.rs`
- why: A vertical tab bar, carried from upstream
- notes: `2026-09-06-viterm-freeze-fork-plan.md`

### `flash-message`

- side: gui
- state: specified
- needs: a person to look at it once built, because all four checks in its spec are visual. The 0.96→1 scale is not a prerequisite: the spec allows dropping it if it cannot be done without re-shaping text per frame
- why: `window:flash(text)`: large centred numerals over the panes for transient feedback, so the tab-jump digits do not have to live in the status bar. Chosen from four rendered candidates
- notes: `2026-09-18-flash-message-unit-spec.md`

### `window-memory-minute-jumps`

- side: gui
- state: proposed
- needs: one jump of more than 1 GB within a minute in a window that has `hidden-window-keeps-priority`, seen in a record of the window's footprint once a minute, with the window's log of that minute. In the first 14 hours of such a window (2026-12-28) the largest rise in a minute was 402 MB, so the cause may be gone
- why: a window's footprint rose by gigabytes for about a minute and fell back. On 2026-12-28 it went from 3,601 MB at 00:20:41 to 8,428 MB at 00:21:45 and to 3,281 MB a minute later, at normal priority and with the usual CPU use; smaller ones of 600 to 1,200 MB were seen six other times since 2026-12-23. The row cache cannot give that much back so fast, and the window's statistics showed no new pictures and no growth of the glyph store. Between 00:21:23 and 00:22:12 it painted often, at 20 to 120 ms a paint. Possible and not checked: a pile of messages that waited for the main thread and was then worked off
- test: the case that makes it jump, once found, leaves the footprint within 200 MB of what it was
- seen: 2026-12-28, in the checks VM: one short peak of up to 514 MB, only in the two test windows that had a command drawer with a strip. Its cause was not looked for, so it may be another one

### `toast-notification-refused`

- side: gui
- state: proposed
- needs: what macOS holds about the application: whether a window ever asked for permission, and whether it was refused, in System Settings, Notifications
- why: every notification of a window fails with `UNErrorDomain error 1`, which is `notificationsNotAllowed`: 393 times in the log of one window that ran from 2026-12-28 to 2026-12-29. The message in the log blames a missing signature, but the application is signed with a fixed identity. An older engine logged the same. The window's program is started by another application bundle, which may be the one that macOS asks about. Not checked
- test: a notification from a window of the installed application appears, or the log names the real reason

### `drawer-slide-tab-bar-rebuild`

- side: gui
- state: proposed
- needs: a recording of a command drawer that opens or closes in a window with many tabs, with a frame that waited for the tab bar
- why: a rebuild of the tab bar runs on the main thread, where the drawer's slide is drawn too. In a window with 145 to 174 tabs the log has 2,432 slow events with a rebuild; it took 34 ms in the median, 57 ms in one of ten and at most 233 ms, so one that falls into a slide costs two frames or more. Nearly all came from `SetRightStatus`, an `Apply` and other notifications, a third each, not from the drawer itself
- test: a slide with a rebuild due in it draws its frames on time, and the tab bar is right when it ends

### `mux-push-queue-bound`

- side: server
- state: proposed
- needs: a sign that the queue grows in practice: the GUI's `get_pane_render_changes` count stops rising while the mux server's footprint climbs. Until that is seen, a change to the push path has nothing to prove itself against
- seen: 2026-11-17, the sign the line above asks for. A GUI read nothing for 41 minutes (stopped: its footprint did not change and its log was silent), and the mux server's footprint rose from 916 MB to 3,294 MB, about 57 MB a minute, on 16 seconds of CPU. It was back at 921 MB within a minute of the GUI running again. The server ran engine `20261018-200420-656e4f47`.
- seen: 2026-12-28, again, with a GUI that was slow and not stopped: macOS ran a covered window at priority 4 (App Nap) from 04:49 to about 11:26 on a busy Mac. The mux server's footprint, never over 1.41 GB in the 12 hours before, stood over 5 GB in 66 of those 372 minutes: 8.0 GB at 05:18, 17.1 GB at 06:55, 2.9 GB one minute later. In the 14 hours after that window was replaced by one with `hidden-window-keeps-priority`, it stayed under 2.55 GB. The server ran engine `20261227-090350-d39f351d`. That the memory was in this queue is inferred from the times, not measured. It also means that a limit on what waits inside the window (`process_unilateral` in `wezterm-client/src/client.rs` starts one main-thread task for each message, without a limit) would leave more waiting here, so this bound has to come first
- why: Each session's outgoing queue (`dispatch.rs`, `smol::channel::unbounded::<Item>()`) takes every push with `try_send`, and `compute_changes()` queues a full `GetPaneRenderChangesResponse` for each output event of each subscribed pane, so one connected client that stops reading grows the server without limit. `mux-render-subscribers` stopped pushes to connections that subscribe to nothing, the multiplier inferred for the server that grew to 296 GB and was killed on 2026-10-08 (queue sizes were not recorded). Since then one server ran from 2026-10-10 to 2026-10-19 between 330 MB and 1.85 GB, and grew 180 MB during seven hours of a saturated GUI main thread on 2026-10-17. If it is built: keep at most one pending render push per pane per session, the newest replacing an unsent one, so a stalled reader costs one push per pane; closing a session whose queue passes a byte limit is the alternative. Measured 2026-12-25 on macOS 26.7.1 with ten panes that print without pause and two attached clients: the server of `e8f84158c` left a request without a reply for 20 s in both runs, and `build` with the lending lock, the raised threads and the lookup thread merged took 3.2 to 9.1 s for the longest one, against 0.1 to 0.4 s with one client. One request had 2,307 main-thread jobs ahead of it with 20 pairs of pane and client, because `SessionHandler::schedule_pane_push` queues a job for every `PaneOutput`, also while one for the same pane and client waits. Jobs of up to 281 ms were CPU time in `process_async`, which writes out its whole backlog in one go. A passive new window during a reopen counts as a second client, by reading. A change could keep one waiting push per pane and client, which sends the newest state, and let the connection's task yield after a bounded amount of writing
- notes: `2026-10-11-per-session-push-queue-still-unbounded.md`

### `client-line-cache-limit`

- side: gui
- state: proposed
- needs: a window that has run `client-line-cache-packed` for 14 days, read with `fork/line-cache-harness/live-check.py`: how far its footprint sits under the ceiling says whether a lower limit is worth an option
- why: With `pr-7704-line-cache-capacity` a client pane caches at most `scrollback_lines` lines, the number the server keeps. With `client-line-cache-packed` a cached line of about 95 columns of coloured words takes 1.35 KB instead of 10 (measured in the checks VM, 2026-12-27), so at `scrollback_lines = 50000` one pane may hold 67 MB and 148 panes 10 GB. The two numbers do different jobs: the server's is how far back a pane can be read, the client's only saves a fetch when a row is drawn again. If it is built: a client option for the cache size, read in `RenderableInner::new` and defaulting to `scrollback_lines`. Passing a lower `scrollback_lines` to the GUI alone with `--config` works, but breaks copying a selection longer than the limit. Either way a row dropped from the cache is fetched again when it is scrolled to.

### `link-scan-grapheme-count`

- side: gui
- state: proposed
- needs: a run of the bytes below in a throwaway window; the fault was found by reading and has not been run
- why: `VecStorage::scan_and_create_hyperlinks` in `wezterm-surface/src/line/vecstorage.rs` walks the graphemes of a row's text as `unicode-segmentation` counts them and moves through the cells beside it. The cells were made by the terminal's own rule for graphemes. Where the text has more graphemes than the row has cells, `self.cells[cell_idx]` goes past the end, and the window that looks for links in that row would panic. Candidate: `printf 'https://example.com \u2605\u200d\u2605\r\n'` on a fresh row. If it does: walk the cells and take the byte offsets from their text, as the string was built from them. Search wezterm/wezterm for a pull request first

### `window-name-resend-same-name`

- side: gui
- state: proposed
- needs: the next reassembly of `build`, because the change is a fixup on `unit/window-name`, which is already merged. `fork/reassemble.sh check` refuses one today: `split-resize-keeps-ratio`, `tab-order-over-protocol`, `mux-window-set-tab-order` and `tab-group-hints` do not contain their bases
- why: In a GUI attached to a mux server, `MuxWindow:set_name` reaches the server only when the name differs from the GUI's own copy of the window (`Window::set_name` in `mux/src/window.rs` notifies only `if self.name != name`, and `mux_notify_client_domain` forwards that notification as `SetWindowName`). Nothing updates that copy from the server, and a client window starts with an empty name, so after `wezterm cli set-window-name` names a window, setting `""` from the GUI changes nothing locally, sends nothing, and the server keeps the name; re-setting a name the CLI changed meanwhile fails the same way. Found by reading `bb40decc4`; the GUI path was not run. Decided: drop the equality check so `set_name` always notifies. Upstream's `set_title` keeps the same check, but there the server pushes title changes back to clients, and names are never pushed, so the GUI's copy cannot be trusted to say whether the server needs the name. A notification without a change costs one PDU. Test: on a throwaway server, name a window with the CLI, then `set_name("")` from an attached GUI clears it. Nothing depends on it today: bootstrap's key names windows with `wezterm cli set-window-name`
- notes: `2026-10-27-gui-set-name-cannot-clear-server-name.md`

### `image-minify-sampling`

- side: gui
- state: proposed
- needs: a design for images drawn at less than half their size, and a look at a drawn result, by a person or a screenshot through Agent Desktop Host
- why: Every image cell is drawn with the nearest-texel sampler: `populate_image_quad` marks the quad `set_has_color(true)`, and the `IS_COLOR_EMOJI` branch of `fs_main` in `wezterm-gui/src/shader.wgsl` reads only `nearest_tex`, while window backgrounds (`IS_BG_IMAGE`) read `linear_tex`. A picture drawn smaller than its own pixels therefore skips source pixels instead of averaging them; bootstrap's image viewer draws from 10% to 1600% and sees it below 100% (read in the shader source, not compared as images). Switching image cells to the linear sampler averages a 2 × 2 block, so it fixes scales down to 50% and still skips pixels below that; scales below 50% need a downscaled copy of the image (the atlas already scales down images that do not fit, `AllowImage::Scale`) or mip levels. Upscaled images should keep nearest sampling, which keeps pixel art sharp, and colour emoji glyphs keep theirs. No wezterm/wezterm issue or pull request covers it (searched 2026-11-25)
- notes: `2026-10-23-image-sampling-and-kitty-animation.md`

### `tab-bar-drag`

- side: gui
- state: proposed
- needs: `unit/tab-groups` (base). Plan `docs/plans/2026-10-20-001-feat-tab-groups-plan.md` U10.
- why: A press, drag and release on a tab or a folded tab group in the fancy tab bar should move it, a group moving its whole run, through `Window::set_tab_order` and `WindowTabOrderChanged` as `move_tab` does; a config that keeps a folder order (bootstrap's `tab_groups.lua`) then reads the new order on its next tick. Today the order changes only through `MoveTab` keys and Lua. The new order is a pure function of (items, dragged item, drop slot), which is the tested seam; no tool here drives mouse input into a native window, so the press path waits for a person.

### `tab-bar-motion`

- side: gui
- state: proposed
- needs: `unit/tab-groups` (base). Plan `docs/plans/2026-10-20-001-feat-tab-groups-plan.md` U11.
- why: When a folded group opens or closes, or a tab moves into its group, the drawn boxes jump between layouts. Keeping each item's previous rect by key and easing to the new one over about half a second, with frames scheduled through `update_next_frame_time` (the spinner's path), would show the move without any Lua during it; with the window unfocused the final layout is drawn at once. `colorease.rs` has curves; nothing eases a position yet.

### `tab-groups-live-check`

- side: gui
- state: proposed
- needs: `unit/tab-groups`, `unit/mux-window-set-tab-order`; bootstrap's `configs/wezterm/tab_groups.lua` driver.
- why: Nothing re-runs the tab groups on an engine. Bootstrap's CI checks the driver on fake window objects only, and its GUI lane runs stock wezterm, which has no `set_tab_groups`. A case in `fork/tab-sync-harness` (or beside it) on a throwaway mux and GUI would open tabs across projects from a checkout map, assert that each project's tabs are contiguous in the server's order and that `tab_bar_fit` counts each folded group as one item, toggle the popup with `window:toggle_tab_group_popup()`, restart the GUI on an edited saved order while tabs arrive over several ticks, and run once more against an engine without the methods to see nothing change. Since 2026-10-21 it should also call `show_tab_group_hints()` and `open_tab_group_popup(i)` and check their returns, and cut a group with marks to a narrow row to see its marks kept (`docs/plans/2026-10-21-001-feat-tab-group-peek-plan.md`). The same steps were run by hand on engine 20261020-072440-1f588a65 against a mux of the same build and one of 20261018-200420-656e4f47. Signal: none: no job runs the tab groups on an engine. Promote when the next change to the driver or to the engine's tab group code is made.

### `tab-order-two-gui-settle`

- side: both
- state: proposed
- needs: `unit/tab-order-over-protocol`, `unit/mux-window-set-tab-order`; bootstrap's `configs/wezterm/tab_groups.lua` driver; a mux server on an engine that takes tab orders.
- why: Once the server owns tab order, every GUI attached to it runs bootstrap's tab groups driver, which calls `MuxWindow:set_tab_order` on a status tick whenever its own arrangement differs from the window's order. Another GUI's reorder arrives as the server's order and the driver follows it as a hand move, so two GUIs that see the same pane directories and checkout map should settle on one order within a tick; nothing has shown it, and a GUI that learns a tab's directory a tick before the other arranges that tab differently for that tick. A case beside `tab-groups-live-check`: two GUIs with the driver on one throwaway server, tabs across projects, then a minute idle, asserting that each GUI's received `TabAddedToWindow` count stops rising after the first arrangement. Signal: `mux.client.recv.TabAddedToWindow` (from `client-resync-counters`) rising in an idle GUI's stats. Promote when the mux server first runs an engine that takes tab orders while two GUIs are attached.

### `tab-order-new-tab-place`

- side: gui
- state: proposed
- needs: `unit/tab-order-over-protocol`
- why: While a tab move made in this client is in flight, a pane list's order is skipped but its new tabs are still added, at the end of their local window (`process_pane_list` appends with `push_tab`). A move sent before the skipped order is read again names every tab of the window, that new tab last, and a server that takes tab orders puts it there: another client's placement of the tab is undone, and every GUI then shows it last. Found by the harden review's fourth gate (invariance) on 2026-10-20 at d63a62ae4. The narrow change: a tab a list adds to an existing local window goes after the tab before it in the list, not at the end; an older server always appends, so nothing changes against one. Test pair: with a move in flight, a list that adds a tab at the front, then a second move, must not send the new tab last; with no move in flight the list's order is shown as now. Signal: none, since nothing records a request that moves a tab no user moved. Promote when a tab another GUI placed is seen at the end after a move here, or when the list application is next changed.

### `tab-group-hint-key-repeat`

- side: gui
- state: proposed
- needs: `unit/tab-group-hints`
- why: `Modal::key_down` is not told when a key is a repeat. A hint letter held past the key-repeat delay opens group k's popup on the press, and the repeat then picks the popup's tab with the same letter, because both hint lists start at the alphabet's first letter. Found by the gate review of 2026-10-21 (build at 8c390b4cd). The change: let a repeat neither pick nor close a tab group modal, by passing the repeat flag to `key_down` or by dropping repeats in `key_event_impl` while one is open. Test: a repeat of the letter that opened a popup leaves the popup open and activates nothing. Signal: none. Promote when a held hint letter is seen landing on a tab, or when the modal key path is next changed.

### `tab-group-modal-pane-paths`

- side: gui
- state: proposed
- needs: `unit/tab-group-popup-keys`
- why: Two key paths reach the pane without passing the open tab group modal a chance to close, so the key arrives with the popup or the hints still drawn. Text an input method commits arrives as `Key::Composed`, which no modal sees, so with a Chinese input source on a hint letter does not pick. An Alt key that `send_composed_key_when_left_alt_is_pressed = false` (or the right or generic Alt setting) sends raw is written to the pane by `process_key`'s `bypass_compose` branch after the modal passed it. Found by the gate review of 2026-10-21 and read in `keyevent.rs` at 7cd3ff040, not run. The change: close a tab group modal on either path before the key goes on, as `key_down_unbound` does for an unbound key. Test: with hints shown, committed composed text and a bypassed Alt key each close them and reach the pane once. Signal: none. Promote when hints or the popup are used with an input method on, or when either path is next changed.

### `resize-answer-three-clients`

- side: gui
- state: proposed
- needs: `unit/resync-no-resize-echo`
- why: `RequestedSize::reconcile_server_size` answers a reported size with the pane's own size once per pair of reported and own size, and a report different from the last one arms a new answer. Two clients alternate between two reports, so the pair stops them (`two_clients_at_different_sizes_settle`). Three or more clients holding one pane at three or more sizes do not stop: a test that tried every order of observations by three clients at 25, 30 and 35 rows found orders where every observation sends, 12 sends in 12 steps from each starting size (run on `unit/resync-no-resize-echo` at `f0870e32a`, 2026-10-28, not committed). Each send changes the server's size, which announces `TabResized` to every client, so such an order keeps itself going; how often real resync timing produces it is not measured. Found by the gate review of 2026-10-28 (`build` at `2413d9898`). The change: spend the answer budget only on this client's own events (a layout resize, a focus), not on a different report, and add a three-client test that searches observation orders rather than one rotation. Until then the unit's guarantee is for two clients.

### `top-level-split-tab-size`

- side: server
- state: proposed
- needs: a choice between carrying wezterm/wezterm#7654 and wezterm/wezterm#8267, which both restore the tab's recorded size after a top level split; a mux restart to take effect
- why: A top level split into a tab with two or more panes shrinks the tab's recorded size (`TabInner.size`) and nothing restores it (wezterm/wezterm#4984). `split-checks-first` checks a split against that size, so a pane moved within such a tab can pass the check and still fail once it is removed, which leaves it in no tab. Reproduced 2026-11-05 on engine `20261105-002721-86455274`, on a throwaway mux server: A, then B split below A, then C from `split-pane --pane-id A --top-level --right`; `split-pane --pane-id A --bottom --move-pane-id C` fails "No space for split!" and C drops out of `cli list`.
- notes: `2026-11-04-failed-move-split-strands-pane.md`

### `guiwin-sync-is-focused`

- side: gui
- state: proposed
- needs: none (independent unit on `upstream/main`)
- why: `GuiWin`'s `"is_focused"` method in `wezterm-gui/src/scripting/guiwin.rs` is registered via `add_async_method` and sends a boxed `TermWindowNotif::Apply` + `smol::channel::bounded(1)` round-trip to read `term_window.focused.is_some()`. In a 9.56-hour live session on engine `20261202-013719-3055b692` (`seq 560`), four separate `update-status` handlers (`bootstrap`'s `configs/wezterm.lua`, `configs/wezterm/tab_attention.lua`, and `wezterm-attention`'s `plugin/runtime.lua`) called `window:is_focused()` `82,902` times (`4.11` async `Apply` round-trips per tick — `52%` of all `158,252` `Apply` notifications), inflating `update-status` wall-minus-busy coroutine wait (`7,780.67 s` wall vs `5,563.09 s` busy). Keeping an `Arc<AtomicBool>` synced in `TermWindow::focus_changed` and reading it synchronously on `GuiWin` eliminates all four async round-trips per tick with zero Lua changes. Signal: `gui.lua.window_call [method = is_focused]` and the gap between `gui.lua.event [name = update-status]` and `gui.lua.event.busy [name = update-status]` in GUI `STATS`. Promote when focused `update-status` wall-minus-busy wait (`~20 ms` p50 after `sync-read-dir` and `unfocused-status-interval`, engine `20261202-224111-758c9fe4`, `seq 8`) becomes the next dominant tail in live telemetry.

### `pr-7199-window-button-room`

- side: gui
- state: proposed
- needs: a check that wezterm/wezterm#7199 still applies to `upstream/main` and merges with `unit/tab-bar-rows`, which moved the spacer into `row_left_status[0]` and the padding into `row_padding`; a window that is not full screen to see the result in
- why: With `INTEGRATED_BUTTONS` in `window_decorations` and `integrated_title_button_style = "MacOsNative"`, a window that is not full screen keeps room for the macOS window buttons in two places in the fancy tab bar: an empty element with a 4-cell left margin before the left status (marked `FIXME: determine exact width of macos ... buttons`), and a 70 px left padding after it, on the block that holds the tabs (`fancy_tab_bar.rs` at upstream `018215269`). wezterm/wezterm#7197 reports the result: the left status overlaps the buttons, and a large gap separates it from the first tab. wezterm/wezterm#7199 (open, one commit, no review as of 2026-12-11) reads the buttons' width from AppKit, uses it for the first margin and for the retro tab bar's fixed 10 cells, and turns the 70 px into half a cell. Read in the code only; not pictured on this machine, where the owner's windows are full screen and neither space is added.
- notes: none

### `command-drawer-reopen-gaps`

- side: gui
- state: proposed
- needs: a case where the program in a closed drawer has work in it, or a drawer seen lost at the moment of a reopen
- why: built on `unit/command-drawer-reopen`. A review of its code at `652fc6aa8` found gaps, by reading. A closed drawer counts as the strip's program whatever it runs: if a key started it with a command of its own after the strip's ended, or before a reload added the strip, a reopen ends it without refusing. `unit/command-drawer-strip` now records which command the pane was started with, so `is_lost_with_window` can compare it. And opening the drawer starts nothing, so the reservation of local starts that a reopen holds does not stop it: one opened between the last check and the end of the old window is lost with what was typed into it. A third refuses for nothing: a drawer's command that could not be started, whose message was hidden by a click beside it, counts as a program that would be lost.
- test: with a strip configured, start another command in the drawer, close it, and ask for a reopen, which must refuse

### `passive-attach-environment`

- side: gui
- state: proposed
- needs: a program that starts a GUI from a window which replaced another one
- why: `WEZTERM_CLIENT_PASSIVE_ATTACH` and `WEZTERM_CLIENT_PASSIVE_DEADLINE` stay in the environment of a promoted window (`unit/gui-reload-handover`, read at `652fc6aa8`), so a drawer, an overlay or a Lua child process inherits them. A GUI started from one attaches passively with a deadline that has passed, and exits with status 2. Panes of the mux server are not affected. Reading both once at startup and removing them would end it.

### `command-drawer-strip-edges`

- side: gui
- state: proposed
- needs: one of them being seen in use
- why: small faults found in two reviews of `unit/command-drawer-strip`, by reading, on `build` at `652fc6aa8` and at `fac662569`. With `window_padding.left = 0` the strip's divider covers the first pixels of the tab's first column. In a tab of about 120 columns or fewer the command palette is drawn over part of the strip, and as the palette takes no clicks, one there goes to the strip's program. While the drawer is open and a launcher or a confirmation is shown, the strip's columns are blank. On `build`, the list of settings sent to the renderer process (`wezterm-gui/src/termwindow/scene.rs`) holds the whole option, with its command, where only `cols` is read. A changed command is missed until the next reload in two cases: the reload came while the strip's command was being started and the key was pressed in that moment too, or that start failed without a pane. A sideways wheel beside the open drawer goes to the drawer's program, at a column of the tab. A press in the drawer and its release beside it, both queued behind one frame, lose what the release does locally, such as copying a selection. A drawer opened by a key during a drag that began on the tab gets the drag's moves with columns of the tab.

### `window-stands-still-in-vm`

- side: gui
- state: proposed
- needs: the same seen on the owner's Mac, or a cause
- why: in the checks VM the picture of a window sometimes stops changing, on the screen itself as well as in `screencapture -l`, while its Lua, its keys and its paint events go on and something else on the screen keeps moving. The app was not in front in any of these runs. Seen 2026-12-25 with a clock in the right status that changes five times a second: on `b39d59b28` in three of four runs of `ToggleCommandDrawer` steps and in one of two runs of a bare window, and on the installed `e8f84158c` in one of two runs. A click into the window made it move again in two of those and did not in two others. The one run of stock WezTerm (20260905-195314-b99b1ca2) that got a window did not stand still, which is too few to tell. `paint_impl` drops the error of `call_draw`, in upstream as well, so the log does not say whether a frame could not be shown; logging it is the first step.
- test: the clock of an unfocused window goes on for a minute, on stock WezTerm and on this one, ten runs each

### `focus-record-after-outside-switch`

- side: mux
- state: proposed
- needs: a way to record the focus that does not bring back the echo which `unit/pr-7871-focus-storm` stopped
- why: after `wezterm cli activate-pane` the server sends `PaneFocused` to every window. A window follows, and since `unit/pr-7871-focus-storm` it does not send `SetFocusedPane` back, so the server's `focused_pane_id` for that window keeps the old pane until the window itself moves the focus. `wezterm cli list-clients` shows the old pane, and whatever asks the server for the focused pane of a window gets it. Traced in the code of `672c91d43` on 2026-12-25; bootstrap's `bin/sidebar` asks the window instead of the server for this reason
- test: two clients, one of them a window; the other moves the focus to a second pane; the window's record names that pane, and no `SetFocusedPane` follows from the window

### `config-reload-stalls-window`

- side: gui
- state: proposed
- needs: a trace of one reload that splits the time between evaluating the config, the palette and resize requests and the paint
- why: a window's main thread waits while a reload evaluates the config, because `Configuration::reload` holds the lock that `config::configuration()` takes. Seen 2026-12-25 12:03 in a window of `e8f84158c` with 153 tabs, macOS 26.7.1, load about 115: one saved config file gave a `notif.Apply` event of 1.1 s, 191 `set_configured_palette_for_pane` requests and 382 `resize` requests, two for each pane, because the tab bar gave up its spare row and took it again. `wezterm show-keys` with the same config, one process at normal priority at load 94 to 130, took 1.9 to 3.4 s, 0.4 to 0.5 s of it CPU time. In 3.4 hours of another window (`b39d59b28`, 191 panes, load up to 315) `window-config-reloaded` ran 12 times, 2.2 s each on average, and 1,748 of 2,384 `set_configured_palette_for_pane` requests took over 100 ms. The main thread can also wait there with a pane's terminal locked, when it handles a key and reads a setting through `TermConfig`; that one never pairs settings with a Lua context, so it could use the read without a lock on the main thread too. A mux server is not concerned when its config turns `automatically_reload_config` off. A change could evaluate the new config without the lock and swap it in, and send a palette only to a pane whose palette changed
- test: a reload whose evaluation takes a second, and a key that arrives in that second reaches the pane within 50 ms

### `reload-panic-ends-process`

- side: both
- state: proposed
- needs: a config that makes `Configuration::reload` panic; none is known
- why: a panic while a reload holds the lock in `config/src/lib.rs` poisons it, and the main thread's next `configuration()` unwraps it, so the window or the mux server ends with every pane. The old configuration is still whole at that moment, so the value can be taken out of the poisoned lock, as `LendingMutex` does. `Current::get` in `config/src/current.rs` treats a poisoned slot as "try again" and would spin; nothing can poison it today. Found by reading, 2026-12-25
- test: a reload that panics leaves the old configuration in place, and `configuration()` still returns it on every thread

### `spawn-pane-off-main-thread`

- side: both
- state: parked, designed, written but never compiled: `archive/parked/spawn-pane-off-main-thread` holds the code and 10 tests
- needs: a sign that it matters: more than 1 opening in 100 over 250 ms in the server's own table (`SpawnV2` and `SplitPane` rows)
- why: `UnixSlavePty::spawn_command` runs on the main thread, and `Command::spawn` waits there until the child has replaced itself by its program. On a busy machine the child first waits for a CPU, and every key waits with it. macOS 26.7.1, load 102 to 238, 250 openings each: 2 over 100 ms on `00d58563a` (the longest 296 ms), 1 on `e8f84158` (152 ms). The design makes the pane at once and lets the thread that waits for the program's end also start it, so that order, focus and closing stay on the code that exists. An await inside `spawn_pane` would place panes in the order in which their programs start. Text sent before the program reads needs a buffer on a base without `unit/input-delivery`
- test: with a program whose start is held up for a second, a key in another pane is answered within 50 ms; two panes opened one after the other keep their order; a pane closed before its program starts leaves no program behind

## Deferred

Decided against for now; each entry's `needs` line says what would bring it back. Not retired; the row returns to Open if the need does.

### `viewer-selection-isolation`

- side: protocol
- state: deferred (2026-09-20)
- needs: A second viewer attached on purpose. Until then this machine wants shared selection: `wezterm cli activate-pane-direction` is supposed to move the one GUI. A codec bump and mux restart for a two-GUI design would be the wrong cost
- why: Focusing a pane in one GUI moves every other attached GUI's active tab, and a GUI receives its own focus echo. Reproduced 2026-09-19 on a throwaway mux: raising one window moved the other from TAB-0 to TAB-2; the trigger is OS window focus, not a headless activation. The bug is real and not this machine's. There is one GUI; a second on `human-main` is forbidden because it acks attention markers, and isolation would not lift that. The freeze is `pr-7763`, not this. Tab order on relaunch is the unit `tab-order-over-protocol`, which does not depend on this. Build it if a second viewer is ever a workflow
- notes: `2026-09-19-mux-viewer-selection-and-tab-order.md`

### `termwiz-repaint-follow-ups`

- side: library
- state: deferred (2026-10-19)
- needs: a program on this machine that paints through termwiz's `BufferedTerminal`, or an upstream reviewer of `blank-row-keeps-reset` asking about one of these. Nothing in the engine does today: outside `termwiz/` and `wezterm-surface/`, no code uses `BufferedTerminal` or `Surface::get_changes` (searched at `df473bbd6`)
- why: Two faults in `Surface::repaint_all()`, found by reading while `blank-row-keeps-reset` was reviewed; neither was run. (1) The backward scan for a trailing run of clears takes a line that has text and ends in `ClearToEndOfLine(color)` as part of the run, so on a screen cleared to a colour the forward pass emits `ClearToEndOfScreen` in place of such lines: `Surface::new(3, 2)`, `ClearScreen(Red)`, `"a"`, a move to row 1, `"b"` would leave `"b"` unpainted. (2) `repaint_all()` does not end with the surface's current attributes, so a delta drawn after a repaint starts from whatever the last line left.
- notes: `2026-10-19-get-text-escapes-drops-reset-after-blank-row.md`

### `kitty-encoded-animation`

- side: server
- state: deferred (2026-11-25)
- needs: a program that needs one image path to both animate and zoom. bootstrap's image viewer, the one user, sends an animated file through the iTerm2 file escape (`OSC 1337 File=`, which plays but cannot crop or offset) and everything else through kitty, which zooms
- why: A kitty transmit of a file (`a=t,t=f,f=100`) is decoded in the `KittyImageFormat::Png` arm of `kitty_img_transmit_inner` (`term/src/terminalstate/kitty.rs`) with `image::load_from_memory` into `ImageDataType::new_single_frame`, so an animated GIF, WebP or PNG shows its first frame only; the iTerm2 escape keeps `ImageDataType::EncodedFile`, which the window plays through `run_decoder_thread`. The note proposed keeping `EncodedFile` for a multi-frame kitty file. That extends the kitty protocol, whose `f=100` means PNG, so it would be a fork-only behaviour. If the need returns, carry wezterm/wezterm#7558 first (open, 2026-02-04): it adds kitty animation control (`a=a`) and replaces an image's earlier placement instead of stacking a new one over it, which is how `chafa -f kitty` animates by sending each frame (not checked here)
- notes: `2026-10-23-image-sampling-and-kitty-animation.md`

### `drawable-wait-bound`

- side: gui
- state: deferred (2026-11-25)
- needs: the stall seen again without another program pushing the GPU to its memory limit, or a wgpu release that lets a Metal surface time out
- why: On 2026-11-14 a window's main thread waited 27 minutes in `-[CAMetalLayer nextDrawable]` (`do_paint_webgpu` → `Surface::get_current_texture` → wgpu-hal metal `acquire_texture`) while a local model server held up to 96 GB of wired memory; the window could not take input or quit, and recovered by itself; the mux and every pane kept running (engine `20261102-192317-c41a7a07`). The wait is one call, not a retry loop: wgpu-hal 25.0.2, the version in `Cargo.lock`, configures the layer with `setAllowsNextDrawableTimeout:false` and ignores the timeout `acquire_texture` is given (`_timeout_ms //TODO`), and wgpu 30.0.2 does the same; `do_paint_webgpu` retries only on `Lost` or `Outdated`, once. gfx-rs/wgpu#9141 (merged 2026-03-08) returns `SurfaceError::Occluded` for a hidden window and does not cover this. Bounding the wait would mean carrying a wgpu-hal patch (allow the 1 s timeout, return a timeout when `nextDrawable` gives nil) and skipping the frame in `do_paint_webgpu`, a dependency patch carried for a stall that only machine-wide GPU memory exhaustion has caused. The mitigation that exists is a memory limit on the other program Slow repaints seen since, cause not examined: one GUI's log from 2026-12-12 04:48 to 2026-12-14 06:19 (engine `20261212-043040-4dc63606`) holds 46 repaints of 1 s or more and 653 of 100 ms or more, as `event_timing` logs them; whether any of them waited in `nextDrawable` was not checked.
- notes: `2026-11-16-gui-repaint-blocked-27-minutes-nextdrawable.md`, `2026-12-12-pane-shader-follow-ups.md`

### `pane-shader-uniform-buffer`

- side: gui
- state: deferred (2026-12-14)
- needs: a profile that shows these allocations in paint time, such as a window with many panes
- why: built on `unit/glsl-pane-shader`. For each pane in each frame, `draw_pane_shader` makes a uniform buffer, a texture view and a bind group, and `render/pane.rs` clones the pane's palette (4 KB). One persistent buffer with dynamic offsets would remove them. Measured harmless at a handful of panes: on `build` at `5c9bd2adb`, paint time per frame was a median 1.98 ms with the shader against 2.20 ms without
- notes: `2026-12-12-pane-shader-follow-ups.md`

### `text-targets-context-above`

- side: gui
- state: deferred (2026-12-22)
- needs: a wrapped path without a file extension that Peek or Quick Select misses in daily use because its message's opening marker is above the screen
- why: `text_targets::visible()` gives the `text-target-spans` event only the visible logical lines, so a handler that tells programs apart by the marker that opens a message cannot see it once it has scrolled away. bootstrap's handler now rejoins file paths and URLs without a marker; in its corpus with markers removed, 72 of 111 Codex cases rejoin and the other 39 are paths without an extension or bare segments. In the case that prompted this the marker was 78 rows above a 42-row screen. A fix changes the event's contract (`docs/config/lua/config/hover_preview.md` promises the visible lines): the handler needs the lines above and the row where the screen starts. Through a mux client it also needs a fetch: `get_lines` in `wezterm-client/src/pane/renderable.rs` returns blank rows for lines it does not hold and asks the server for them, so the first hover would resolve without the marker unless the targets are resolved again when the lines arrive. Read in the code, not run
- notes: `2026-12-20-text-targets-viewport-drops-marker.md`

### `open-group-fit-cost`

- side: gui
- state: deferred (2026-12-22)
- needs: a profile in which `build_fancy_tab_bar` is a large part of a slow frame
- why: with `tab_group_expand_active`, `fit_titles_open` fits the titles a second time and builds the open group at each cut it tries. In the checks VM, engine `20261222-010114-89d52f4d`, 98 tabs in 4 rows with 8 groups of 8, six alternating rounds in one process, a paint that rebuilds the bar took a median 7.8 ms with the active tab in a group and 4.3 ms with a lone tab active, up to `call_draw`; with the option off, 3.3 ms in both cases. The difference covers the second fit and drawing the open group together; the two were not separated. The `tab bar rebuilt` figure in the slow event log cannot show it: that times `update_title_impl`, and the fit runs later, in paint. Measuring the open width once per cut and reusing it would be the first thing to try
- notes: `2026-12-14-open-group-fit-rebuild-cost-unmeasured.md`

### `drawer-reopen-compares-command`

- side: gui
- state: proposed
- needs: a drawer that runs another command than the strip's, which today only a key bound to another command starts after the strip's own has ended
- why: `CommandDrawerState::is_lost_with_window` (`unit/command-drawer-reopen`) lets a window be replaced while its drawer is closed and any strip is configured, whatever the drawer runs. The next window starts the strip's command, so another one ends unasked. `CommandOverlayState::is_lost_with_window` (`unit/hidden-overlay-reopen`) compares the commands; the drawer would do the same with the command that it was started with.
