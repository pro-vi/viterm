# stats: count the values over 30, 100 and 250 ms in each timing row

## Problem

With `periodic_stat_logging` set, the timing rows print p50, p75 and p95 over
the whole life of the process. After some hours those barely move, so they do
not show that keys were slow for the last ten minutes, and two printed sets
cannot be subtracted to find out: a percentile has no difference.

## Change

Each timing row ends with three more running counts, after `count` and `total`:

```
STAT                                     p50       p75       p95       count total     >30ms >100ms >250ms
Key(mux.server.pdu, [pdu = ListPanes])   30.02ms   31.06ms   150.99ms  4     216.00ms  2     1      0
Key(pdu.size, [pdu = ListPanesResponse]) 200278015 200278015 200278015 1     200000000 -     -      -
```

(Recorded here: 5, 30, 31 and 150 ms, and one size of 200,000,000 bytes.)

- `>30ms` is the number of values that took longer than 30 ms since the process
  started. A value of exactly 30 ms is not counted.
- The difference between two sets, divided by the difference in `count`, is the
  share of the values recorded between them that were slow.
- The values are counted as they are recorded. The histogram keeps 2
  significant digits, so it cannot tell a value at a limit from one just over
  it.
- A `.size` row holds bytes, not durations, and prints `-` in the three
  columns, so every row has a value under each name.

The limits are fixed: there is no new option. The rate and counter tables and
the Lua getters in `wezterm.metrics` are unchanged. The table's columns are not
described in `docs/`, so there is no documentation to update.

This builds on two earlier changes: the one that adds `count` and `total` to
these rows, and the one that moves the statistics into the `wezterm-stats` crate
so that the mux server prints them too.

Recording a value does three comparisons more, under the lock it already takes.

## Evidence

All of it is from the unit branch, on macOS 26.7.1 on Apple Silicon with debug
builds, except where a line says otherwise.

- `cargo fmt --all -- --check` passes.
- `cargo test -p wezterm-stats` passes: 6 tests; the crate has no doc tests.
- Two new tests. One records each limit exactly, each limit plus 1 ns, and 4 s.
  The other prints a timing row and a size row and splits the header and the rows
  on whitespace. Two older tests, for a size row and for an empty histogram, now
  expect the three added cells.
- 13 defects were planted one at a time in a copy, and each failed at least one
  test: counting a value at the limit, counting the histogram's rounded value,
  counting only the highest limit passed, overwriting instead of adding, ignoring
  whole seconds, a moved limit, column names reversed, column names of two words,
  the three names placed before the others, a timing row without the cells, and a size row without
  the cells, with blank cells, or with counts in them. The unchanged copy passes.
- Known durations through the real recorder and printer: 5, 30, 31 and 150 ms
  print `2 1 0`; after 20, 100, 101 and 4000 ms more the row prints `5 3 1`, so
  the difference between the two sets is 3, 2 and 1 of 4 values.
- A mux server on a socket of its own printed the columns in each of its 21 sets.
  A script that splits the header on whitespace read all 340 rows (55 timing
  rows, 170 size rows and 115 rows of the other two tables), and none had too few or too many values.
- A window (`wezterm-gui`, WebGpu, in a macOS 26.6.2 virtual machine) printed them
  too: the script read all 55 complete rows, 22 of them timing rows, in 19 sets.
  The last line of that log is cut short because the window was ended while it
  was writing. No duration is taken from this run.
- Cost: 0.7 to 0.9 ns more per recorded value (5.05 to 5.79 ns and 5.28 to
  6.17 ns, the minimum of 41 rounds, optimized copies of the old and new function
  on a machine at load 275 to 288, so approximate). The table goes to unbuffered
  stderr in many small writes, as before, so three more columns also mean about
  half as many writes again for each printed histogram table, on the statistics
  thread.

## How this was made

An AI coding agent (Claude Opus 5.6, in Claude Code) wrote the change, its tests
and this text, and took the measurements above. It is not tested by hand by the
owner yet.
