---
tags:
  - multiplexing
---
# `log_mux_requests = false`

{{since('nightly')}}

Set this to `true` to find out which program asked a mux server to close
a pane, start a program or change a window. The default is `false`.
The option applies to new connections to the standalone mux server and to
a GUI's own socket. Each process writes its own file.

Look for `mux-request-log-<pid>.jsonl` next to the ordinary log in the
WezTerm runtime directory. Each line is a JSON object with the time,
connection number, socket path or TLS peer address, request name, and
the pane, tab or window ids in the request, if any.

* `taken` means the server accepted the request. If the operation fails,
  a second line says `failed`. If it opens a pane, a second line says
  `opened` and gives its `new_pane_id`.
* A socket that only answers questions logs each refusal as `refused`.
* The server omits reads, routine resize, focus and palette updates.
  It logs only the first input to each pane on a connection, whether
  a key, mouse event, paste or write. Refusals always get a line.

On macOS and Linux the server asks the local socket for the peer's pid
when it accepts the connection. It records up to 12 processes starting
there and going up to the server or pid 1. Each has a pid, executable path
and start time (Unix microseconds on macOS, clock ticks since boot on
Linux), when available. The server also records the pane id when it
recognizes a pane's root process. A proxy appears as the peer.
If the client exits quickly, only its pid may be available. If the
socket no longer supplies even a pid, the request is still logged without
a process list. Windows and TLS connections also omit the process list.

The file can reveal program paths and when a pane received input.
It excludes input contents and lengths, command arguments, environment
variables, working directories, titles, names supplied by clients and
error messages.

On Unix the file has mode `0600`. Before a line would take it over 5 MB,
it replaces the previous `.1` file. At startup the GUI removes logs
older than a week. Writing is asynchronous. If the queue fills or a write
fails, the next successful line gives the number of `dropped` lines.
The last entries may be lost when the process exits.
