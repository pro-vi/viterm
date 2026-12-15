# `hover_preview`

Hold a modifier over matching terminal text to start a preview program.
A visible preview stays when the pointer moves off the match, until the
modifier is released. Press Return while the preview is visible to keep
it, or Escape to dismiss it.

This feature is off by default. The program must understand the pipe
protocol below. Setting an ordinary file opener here will not work.

```lua
config.hover_preview = {
  mods = 'ALT',
  domains = { 'local' },
  command = { '/usr/local/bin/preview', '--stdin' },
  rules = {
    { regex = [[(?:~/|/|\./)[\w./-]+\.(?:png|pdf)]], format = '$0' },
  },
  delay_ms = 180,
}
```

- `mods` is the modifier combination to hold. A bare pointer never
  launches a program. The window system must report modifier changes
  for a stationary pointer to trigger a preview.
- `domains` lists the exact names of eligible pane domains. The program
  always runs on the GUI machine. Include only domains whose paths make
  sense there. A domain name cannot identify an SSH session started
  inside the shell.
- `command` contains the executable followed by fixed arguments. The GUI
  launches it directly. Terminal text is never interpolated into arguments.
- `rules` use the same syntax as [hyperlink_rules](hyperlink_rules.md).
  Matching uses the text under the pointer in the hovered pane, including
  soft-wrapped rows. When matches overlap, the longest highlighted span
  wins. The span is highlighted while the preview is visible and the
  pane still displays the match. The user's
  selection and clipboard stay intact.
- `delay_ms` is an optional dwell time in milliseconds, defaulting to zero.
  A short delay lets modifier shortcuts finish before a helper starts.

## Visible text targets

The preview and [QuickSelectArgs](../keyassignment/QuickSelectArgs.md)
can share a list of rules. They resolve a value and the specific cells
that display it. You can point at any of those cells. A terminal soft
wrap is already part of the same logical line.

An explicit OSC 8 hyperlink supplies its destination when the rule
matches the entire URI. A link label can differ from the destination.
Apply the same checks to both kinds of input. Treat a URI supplied by a
terminal program as untrusted.

When a program prints its own line breaks, it can be ambiguous which
rows belong together. The optional synchronous `text-target-spans`
event receives the visible logical lines as one string separated by
newline characters, and the pane width in cells. Return a list of
groups of slices. Each slice is a table of three numbers, the logical
row, first byte and last byte. All three are one-based, and the last
byte is inclusive. Slices must be on consecutive rows and start and end
on whole cells. Only whitespace may be omitted at a join.

For example, a program might print `  report-` on the first row and
`  final.pdf` on the second. This minimal handler recognizes that pair.

```lua
wezterm.on('text-target-spans', function(text, cols)
  if text:match('^  report%-\n  final%.pdf') then
    return { { { 1, 3, 9 }, { 2, 3, 11 } } }
  end
  return {}
end)
```

Rules run on the joined text before individual rows, so a matching
`report-final.pdf` takes priority over `final.pdf` alone. The indentation
is outside the target. The callback runs on the GUI thread. Avoid
blocking calls, logging the terminal contents or changing the pane.

## Preview program

Each match gets its own process. Standard input begins with a UTF-8 JSON
object on one line followed by a newline. For example,

```json
{"text":"./result.png","cwd":"/tmp/build","anchor":{"x":270,"y":620,"left":-24,"top":-10,"width":144,"height":24}}
```

`text` is the rule's formatted match. `cwd` is the hovered pane's working
directory, or `null` when unknown. An advertised working directory that
cannot be converted to a local file path disables the match.

The optional positioning information in `anchor` lets the helper avoid
covering the highlighted text. `x` and `y` are the mouse position in
desktop pixels, measured right and down from the top left. `left` and
`top` are signed offsets from that position to the top left of the text.
Offsets and `width` and `height` use the window's backing pixels. The
area spans the pane width for a match on multiple rows.

Treat both as untrusted input. Validate paths and display content without
executing it. A preview should leave the terminal in the foreground.

Once the preview is visible, write `ready\n` to standard output and flush it.
Until then, Return and Escape keep their usual bindings, and the helper is
dismissed when the pointer leaves the match or the match changes. From
then on the preview stays through both, while the modifier is held.

Return sends `keep\n` on standard input before closing it. The helper can
now keep its window and take focus. An end of file without that message
means dismiss, including when the helper is still starting. The process
must exit or close its preview in response.

Standard input closes without `keep\n` when the modifier is released or
another is added, any other key is pressed, a mouse button or the wheel is
used in the window, the window is resized or loses focus, or the
configuration is reloaded. A change of the active pane does not close a
visible preview.

While a preview is visible, pointing at another match starts a helper for
that match, and the first preview is dismissed when the second reports
`ready`, so the two can overlap for a moment. Before a preview is visible,
pointing at another match dismisses it at once.

A preview window that the pointer can enter should write `inside\n` when
the pointer enters it and `outside\n` when it leaves, flushing each line.
While the pointer is inside, the terminal starts no other preview,
because it may still receive pointer motion for the text under the
preview. Other output lines are ignored. The terminal stops reading the
helper's output once it has sent `keep\n` or closed standard input, so a
later report can fail to write. Ignore that failure.
