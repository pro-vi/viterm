# Record which program asked a mux server to change something

A script can run `wezterm cli kill-pane` and exit before anyone notices the
missing pane. A process listing can no longer identify the caller, and the
server's ordinary log has no record of the close.

## Behavior

Set `log_mux_requests = true` to keep that record. It defaults to `false`
and applies to new connections to both the standalone server and a GUI's
own socket.

On macOS and Linux the server asks the local socket for the peer's pid at
accept time. It follows up to 12 processes, including the peer, stopping
at the server or pid 1. Each gets a pid, start time and executable path
when available. A pane's root process also gets that pane's id. One line
can tell you that Python under the shell in pane 12 ran the CLI to close
pane 37.

A proxy appears as the peer. A client that exits immediately may leave
only a pid or no process details. The server never takes the pid from
the client. TLS records the peer address. Windows omits the process list.

The server records accepted changes and all refusals, with the time,
connection number, socket, request name and target ids. A second line
reports failure or the id of a newly opened pane. Reads and routine resize,
focus and palette updates get no line. Keys, mouse, paste and writes share
one entry for the first accepted input per pane on a connection. A line
per key could reveal the length of a password.

The log can reveal program paths and when a pane received input. It
excludes request text, arguments, environment variables and error messages.
Each server writes `mux-request-log-<pid>.jsonl` beside its ordinary log,
with mode `0600` on Unix. A writer thread rotates at 5 MB and keeps one
backup. If the bounded queue fills or a write fails, the next successful
line gives the number dropped. Queued lines may be lost at process exit.

## Prerequisites

This uses the list of reads and the refusal decision introduced by the
separate control socket change. Logging works with that option on or off.

## Evidence

- `cargo fmt --all -- --check`, `cargo check --locked` and `cargo test`
  for codec, config, mux, procinfo, wezterm-mux-server and
  wezterm-mux-server-impl pass.
- Tests cover all 33 requests, search the whole file for marker text and
  check peer identity, first input, refusals, outcomes, losses, permissions
  and rotation. In a private copy, 53 deliberate defects failed at their
  expected assertions.
- After a script and its CLI exited, the log still identified the CLI,
  interpreter, shell, source pane and server. A refused close left its
  target alive. The stock client from release 20260905-195314 was also
  identified. A marker reached the pane via `send-text` and appeared in
  neither log.
- On one connection the debug server recorded 200 real closes in 644 ms
  and replied to all in 648 ms. An earlier run took 2.16 seconds and
  also recorded every close.
- A GUI in a virtual machine logged a close through its own socket. The
  original pane stayed open. An authenticated TLS connection on loopback
  logged the correct address and source port without a process list.

## How it was tested

An AI coding agent wrote the code, ran the tests and measured the requests.
Runtime checks used macOS, with WebGpu for the GUI. The Linux socket and
process queries were cross-checked with `cargo check` for aarch64 Linux.
The full Linux and Windows builds were not tested. No manual test by the
owner is claimed.
