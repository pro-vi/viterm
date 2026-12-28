# client: keep the lines cached for a mux pane compressed

## Problem

A GUI attached to a mux server caches up to `scrollback_lines` lines for each
pane. The server compresses each line before it sends it
(`compress_for_scrollback`), but `SerializedLines` expands it into cells again
to take out the links and images. So the client received one `Cell` per column,
each with a heap allocation of its own if its color is a true color, and kept the
line that way. Ten panes with 8,000 lines of colored words each took 756 MB.

## Change

In `wezterm-client/src/pane/renderable.rs` the cache holds `CompressedLine`
instead of `Line`. A `CompressedLine` can only be made by compressing a line,
so the type covers every line that enters the cache: lines pushed with a
change, fetched lines, and lines edited by local echo prediction. It is made
after the links were looked for and the images attached, because both expand a
line.

This needs wezterm/wezterm#8293. A compressed line recorded a width of 1 for a double-width last
cell, so `set_last_cell_was_wrapped` split that cell in two and
`get_logical_lines` stopped after the second row of a wrapped line whose first
row ended in one. wezterm/wezterm#8293 takes the width from the bitset of double-width cells.

The number of cached lines, the wire format and the configuration do not change.

## Evidence

Memory, measured in a macOS 26.6.2 virtual machine: two GUIs side by side, each
attached to its own mux server and built from one tree that carries other
patches, one GUI with this change and one without. Every line of the scrollback
was read through the GUI, so that all were cached. Growth of the memory
footprint per cached line, over 20,000 lines in ten panes:

| lines of about 95 columns | before | after |
|---|---|---|
| words, one in four in another true color | 10,089 bytes | 1,349 bytes |
| Chinese, another true color every 6 characters | 12,250 bytes | 1,289 bytes |
| palette colors, changing every 8 columns | 3,573 bytes | 1,224 bytes |
| no color | 3,047 bytes | 537 bytes |

With 8,000 of the first kind in each pane the GUIs grew from 73 MB to 829 MB and
to 172 MB. Lines with another true color in every column do not get smaller:
12,097 bytes before and 12,868 after (30,000 lines, not read back in full).

Time, on the same lines in a program that runs the client's own steps on an M5
Max. CPU time per line in microseconds, median of 22 runs, the two sides taking
turns:

| | taken into the cache | read for a paint, unchanged | read for a paint, changed |
|---|---|---|---|
| words | 13.6 → 15.6 | 7.4 → 5.1 | 11.8 → 9.3 |
| Chinese | 12.4 → 13.7 | 3.0 → 2.0 | 7.5 → 6.1 |
| palette colors | 14.8 → 16.6 | 2.6 → 2.2 | 6.6 → 6.2 |
| no color | 8.2 → 8.7 | 1.4 → 1.2 | 4.2 → 3.9 |
| a color in every column | 15.6 → 21.8 | 11.4 → 11.2 | 24.0 → 23.8 |

A line is taken in once for each change and read for each paint. The lines on
screen are compressed too: reading them got no slower. In the GUI itself, with the
whole screen redrawn 20 times a second, the median of `paint_pane.lines` was 3.2
to 3.9 ms before and 3.4 to 3.8 ms after (four runs each, on a busy machine).

What is shown: both GUIs were given the same 200 rows with colors, Chinese,
Japanese and Korean text, emoji, links, an image and wrapped lines. Pictures of
the newest rows, of rows scrolled back to and of quick select are equal in every
pixel. `get_logical_lines_as_text` and `get_lines_as_escapes` return the same
text, and so does `wezterm cli get-text --escapes` for old and new rows, through
either GUI and from the server.

Tests, on this branch: `cargo fmt --all -- --check` passes, and so do `cargo test`
for wezterm-client (3), wezterm-surface (43), wezterm-term (53), codec (7),
termwiz (45) and mux (4), and `cargo check -p wezterm-gui`. The new tests:

- `lines_are_compressed_however_they_reach_the_cache`: pushed, fetched, fetched
  again, and changed by a predicted key or paste.
- `a_cached_line_reads_back_as_the_server_has_it`: rows printed in a terminal go
  through the wire format and the cache. Cells, length, change number and line
  attributes must match, for true color, double-width characters, emoji, links,
  an image, blanks at the end, an empty and a double-width row, and a wrapped row.
- `a_predicted_combining_character_can_be_deleted`: Backspace and Delete after a
  combining character that local echo prediction had put into a cell of its own.

Seven defects were planted one at a time, and each made one of the first two tests fail:
new lines or predicted lines not compressed, links looked for afterwards, blanks
at the end dropped, and line attributes, images or the change number lost. The
third test panicked before a predicted edit expanded the line first.

## Known differences

- With `unicode_version` below 14 (the default is 9), the server counts an emoji such as U+2764
  U+FE0F as one column and the client as two. If a line ends in one, its cached
  length is now one more. From the code, the end of that line in copy mode is
  then the second column of the emoji.
- From the code: if local echo prediction puts a combining character into a cell
  of its own, it joins the character before it until the server's reply arrives.

## How it was made

An AI coding agent wrote the change, the tests and this text, and ran the
measurements. Nothing was tested by hand. Only macOS was tested.
