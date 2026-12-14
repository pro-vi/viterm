# Preview the text under the mouse while holding a modifier

A terminal often prints a local file name. Opening it just to see which
image it contains interrupts typing. This change lets a configured helper
show a temporary view while the terminal keeps focus.

## Behavior

The optional `hover_preview` config specifies modifiers, domains, match
rules, a dwell time and a command. It is off by default. It uses the
existing hyperlink rule syntax and the pane's logical lines. A match may
cross a soft wrap. Painting the highlight leaves the selection alone.

The GUI sends one JSON line through the helper's standard input. The line
contains the match, the working directory if known and the location of
the matched text. There is no shell expansion. The helper decides what is
safe to display. A preview can handle Return or Escape only after it
reports readiness. Return sends a keep message. On cancellation the GUI
closes the pipe, even if the helper is still starting. Other shortcuts
remain available.

## Evidence

The patch was tested separately against `cab251610` on Apple silicon.
`cargo check`, `cargo fmt --all -- --check` and `cargo test -p config -p
wezterm-gui` passed. Tests cover a soft wrap next to a wide character,
multiple captures, Return before and after readiness, release, Escape
and unrelated key bindings. Each failed on its corresponding deliberate
fault in a test copy.

In a macOS 26.6.2 VM, scripted mouse movement and modifier events drove a
WebGPU window directly and through a separate Unix mux. A native test
viewer received the match, appeared clear of the path, left the terminal
in front and closed on release. Return kept the same window. The shell
received neither Return nor Escape. With the domain omitted from the
allowlist the viewer never started. A full-screen run exercised the
existing toggle binding outside previews.

## How it was tested

An AI coding agent wrote the code and ran the checks, including the GUI
tests with synthetic events. No manual hardware test is claimed. Other
window systems were not tested. A stationary pointer needs a modifier
event from the window system.
