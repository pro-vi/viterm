# surface: keep the length of a clustered line when expanding it

## Problem

Characters that arrive one at a time get cells of their own: an emoji and then
its skin tone, or the two halves of a flag. A clustered line stores only their
text, so expanding it joins them into one grapheme and yielded fewer cells than
the line's length had counted. Code that checks a column against that length and
then indexes the cells goes past the end:

```
printf '\U1f44d\e[m\U1f3fd\e[3G\e[P'
```

panics with `removal index (is 2) should be < len (is 2)`, and so does scrolling
within left and right margins. In the mux server the panic ends the thread that
reads the pane's output, and the pane goes away together with its program.

## Change

`ClusteredLine::to_cell_vec` fills the expanded line with blanks up to the
length, with the attributes of the last cluster. The two characters still join,
as before.

Code that compares a column with the length before it indexes the cells needs no
change of its own.

## Evidence

On a mux server without this change, a pane whose program printed the emoji and
its skin tone in two writes and then deleted a character disappeared together
with that program, while the pane beside it went on.

Three tests fail without the change:

- `expanding_joined_cells_keeps_the_length` in wezterm-surface.
- `test_dch_after_cells_joined`: the two halves of a flag, and an emoji with its
  skin tone, in 2 to 7 columns, with a character deleted at every column.
- `test_scroll_margins_after_cells_joined`: a line scrolled over the joined
  characters within left and right margins, up and down.

All tests of wezterm-surface, wezterm-term and termwiz pass with it.

## Known limit

From the code: after such a join the characters to its right are drawn too far
left until the program draws them again. That was so before.

## How it was made

An AI coding agent found the fault, wrote the change, the tests and this text.
Nothing was tested by hand. Only macOS was tested.
