# Share text targets between Quick Select and hover previews

A terminal program can print `shot-0` on one row and `2.jpg` on the
next, preceded by indentation. Both a mouse preview and a keyboard
picker can then mistake the second fragment for a different file.
A hyperlink can also display a short label without printing its target.

## Change

Associate the resolved value with the display cells that identify it.
A single target may occupy several runs of cells. Keep the continuation
legible by placing the Quick Select label only at the beginning.

An explicit OSC 8 link must match a complete destination. For applications
that insert line breaks, a synchronous `text-target-spans` event can
identify consecutive slices of visible logical lines. The GUI validates
the slices and resolves byte positions to display cells. Standard soft
wraps require no callback.

`QuickSelectArgs.target_rules` uses the same rules as hover previews.
The existing search still handles the full scrollback. In the visible
area a target can replace several fragments, while a wider match retains
its original meaning. The selection supplies the resolved value to copy,
paste and action callbacks. Beginning a new selection clears that value.

## Evidence

Checked the standalone branch at `d9d1094f6` on its hover preview base
`9153bfd4d`. The formatting check, workspace check and tests passed
in config, wezterm-surface and wezterm-gui. Five tests each failed
on a corresponding fault planted in a temporary source copy.

A macOS 26.6.2 WebGPU guest used a separate Unix mux and a 77-column
terminal. The old build treated the continued name as `2.jpg`. With
the change, the image from each full path matched the rendered pixels
from both rows. Moving within the name kept the same window.
Indentation did not trigger a preview. An OSC 8 label resolved to the linked
image. Keyboard selection callbacks received both complete paths with
no embedded whitespace from wrapping. The test redirected the copy
destination and opener to capture their arguments. Additional runs
covered full screen, inactive splits and an excluded domain.

An AI coding agent implemented and tested this change using generated
input events. No manual hardware test or test on another OS is claimed.
