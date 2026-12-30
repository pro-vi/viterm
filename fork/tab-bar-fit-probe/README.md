# Tab bar fit probe

Shows whether `window:tab_bar_fit()` still hands out the report of the last
painted tab bar after the window has changed size. A throwaway window with 40
tabs makes 17 size changes (window size and font size) and 6 changes of
`tab_min_width`. Its Lua reads the report about 40 times right after each
change and once more after 2.5 s, when the bar has settled. A report that
differs from the settled one at the same width and option is an old report.

The active tab prints all the time and `max_fps` is 2, so a paint has nearly
always just happened when the size changes, and the next one comes up to
500 ms later. In a quiet window the paint follows the resize too closely for
Lua to read anything in between, and the old report is never seen.

Run it in the checks VM, from inside `~/Development`, with the GUI at a path
no earlier run used (the VM can keep running a replaced file):

```sh
checks-vm run --timeout 4800 -- fork/tab-bar-fit-probe/run.sh \
  $PWD/target/<new name>/wezterm-gui $PWD/target/qa/tab-bar-fit/<name>
```

It runs the window twice in each of two forms. In `report` the handler only
reads. In `follow` the `update-status` handler also sets the row count to
`rows_min`, as a config would. The last argument changes the number of times.
`check.py <run>.jsonl` judges a recorded run again. A run took 2 to 13 minutes
while the Mac was at load 180 (2026-12-24).

Use a release build. On 2026-12-24 the reads fell between a change and its
paint in 89 of 92 changes with a release build, and in 6 of 92 with a debug
build, where the main thread stood still for seconds at a time and the frame
interval was often over before the change. One of its four runs exited 3.

| exit | meaning |
|---|---|
| 0 | pass: in every run at least one read fell between a change and its paint, and every such read was `nil`; after each change the last `update-status` read the new report; no event came in the 6 s after the last change |
| 1 | an old report was handed out, an `update-status` was missing, or the events did not stop |
| 2 | wrong use, or not in the checks VM |
| 3 | a window did not finish, or a run cannot tell: no read fell in the gap, or the settled readings disagree |

Reads in the gap are a matter of timing, so their number differs from run to
run, and `check.py` prints it with the number of changes it came from. Compare
a pass with failing runs that caught about as many. In `follow` a `nil` read
after the handler has set the rows is not counted: a new row count makes the
report `nil` on its own.
