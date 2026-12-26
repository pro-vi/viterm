# Keep a visible hover preview until the modifier is released

A hover preview closes as soon as the pointer leaves its match. A
preview of a long file or a large picture cannot then be reached:
moving toward it to scroll or resize it dismisses it.

## Change

Keep a preview that has reported `ready` while the modifier is held.
The pointer may leave the match and the window. A key, a mouse button
or the wheel in the window, a resize, loss of focus and a
configuration reload still dismiss it. A match whose preview is not
yet visible still goes with the pointer, and pane output still cancels
it when the text under the pointer changes. Output no longer closes a
visible preview. The highlight is drawn only while the pane still
displays the cells of the match.

Pointing at another match starts its helper. The first preview is
dismissed when the second reports `ready`, which removes the blank
interval between the two. A helper whose window the pointer can enter
may report `inside` and `outside` on lines of their own. No other
preview starts while the pointer is inside, because the terminal may
still receive motion for the text under that window.

The helper's output is read as bytes in pieces of at most sixteen. A
report counts only on a line of its own. The preview ends when the
helper exits even if another process still holds its output open.

## Evidence

Checked the standalone branch at `bf0a079bd` on its text targets base
`d9d1094f6`. The formatting check passed and all 35 wezterm-gui tests
passed. Seven faults planted one at a time in the source each failed
the tests written for them, and the source was restored afterwards.

A macOS 26.6.2 guest ran a release build that contains this change,
with WebGPU and a native test viewer as the helper. Posted pointer,
wheel and modifier events held Option over a cited path. The preview
stayed when the pointer left the path and while it was over the
preview. A scroll and a press in the preview left the terminal in
front, and releasing Option then closed the preview, so the terminal
still had the keyboard. Return kept the window. While the pointer was
over the preview, where it covered part of the terminal window, the
terminal logged 71 pointer events in 4.7 s. That motion is what the
`inside` report exists for. The run put no second match under the
preview, so only unit tests cover the rule that then starts no other
preview. The rule that stops the highlight has no test, because it
needs a pane.

An AI coding agent implemented and tested this change using generated
input events. No manual hardware test or test on another OS is claimed.
