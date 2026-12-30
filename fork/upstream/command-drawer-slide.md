# Let the command drawer slide open from its strip and shut to it

With `command_drawer_strip` the drawer's program is in view before and after
`ToggleCommandDrawer`, narrow and then wide. The width changed in one step, so
a program that moves what it shows from one layout to the other could start
only after the window had jumped, and on the way back most of it was cut off
at once.

## Behavior

`command_drawer_strip` takes `slide_ms`, by default 0, which keeps the one
step. With it the drawer's right edge moves between the two widths in that
time, softly at both ends and by pixels. The pane is resized to the columns
that fit, for the first time as soon as the slide begins, which is how the
program learns of it. The keyboard changes hands at the beginning, and a
toggle half way turns the slide back from where it is. No pane of a tab
changes size.

A frame drawn by the separate renderer process was dropped if a pane had
another size by the time it was ready. One with a sliding drawer always would,
so its width is left out of that comparison.

It needs the strip and the in-place GUI update.

## Evidence

- `cargo fmt --all -- --check` passes, and so do `cargo test` for config (22)
  and wezterm-gui (243).
- `a_slide_goes_from_one_width_to_the_other_and_back_from_where_it_is` and
  `a_frame_of_a_sliding_drawer_is_shown_though_the_drawer_went_on` were seen
  to fail with a part of the change taken out: the first resize when it opens,
  the first when it closes, turning back from where it is, and the comparison
  without the width.
- The drawer's GUI test without a strip passes on a debug build of this
  branch.
- With a strip whose drawer slides, six checks of the same test fail on this
  branch: the strip as the cursor's row, the wheel beside the open drawer, a
  command that does not start, and a reload that names another one. Its base
  holds the strip as it was before those were fixed. On a build with the fixed
  strip all of them pass, with `slide_ms` and without.
- A film of that build in a virtual machine, ten slides at 500 ms, two of them
  turned back half way: a program that moves dots by the columns it is given
  keeps them within a tenth of the way of the edge in 93 of 97 frames. The
  window's own work for a frame is 0.4 ms in the median and at most 14 ms while
  it slides; longer frames waited for the machine's display.

## How it was tested

An AI coding agent wrote the code and ran the checks, including the GUI
tests with synthetic events. No manual hardware test is claimed. Only macOS
with the WebGPU renderer was tested.
