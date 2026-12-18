# mux: replace per-pane PTY socketpair with bounded in-process byte queue

`read_from_pane_pty()` previously created a kernel `AF_UNIX` `socketpair` with
1 MiB `SO_SNDBUF`/`SO_RCVBUF` for every pane to decouple blocking PTY reads
from `parse_buffered_data()`. Routing an in-process single-producer /
single-consumer byte stream through kernel sockets had three failure modes:

- On macOS under kernel mbuf pressure (for example when many TUI panes redraw
  together after a resize), blocking writes to `AF_UNIX` `SOCK_STREAM` return
  `ENOBUFS` instead of waiting for buffer space. `read_from_pane_pty()` treated
  any `tx.write_all()` error as fatal, breaking the PTY reader loop and tearing
  down live panes.
- Every pane consumed two extra file descriptors and hit platform socket buffer
  limits (see wezterm/wezterm#2466, wezterm/wezterm#3107, wezterm/wezterm#6712).
- On PTY EOF, `read_from_pane_pty()` scheduled pane removal or
  `prune_dead_windows()` before `parse_buffered_data()` finished draining
  buffered bytes, dropping trailing output and OSC events on short-lived
  commands (fixes wezterm/wezterm#7895; incorporates the EOF drain
  synchronization from wezterm/wezterm#8419).

This change replaces `allocate_socketpair()` in `mux/src/lib.rs` with a bounded
in-process byte queue (`PtyByteWriter`/`PtyByteReader`) backed by
`parking_lot::{Mutex, Condvar}` and a lazy `VecDeque<u8>`:

- Preserves the 1 MiB backpressure bound, reader/parser thread parallelism, and
  coalescing delay (`wait_readable` replaces `pollfd`/`POLLIN`) without kernel
  mbufs or file descriptors.
- Writes through `VecDeque<u8>`'s `std::io::Write` implementation (bulk
  `memcpy` into the ring buffer) and releases oversized (>64 KiB) burst
  allocations back to 0 bytes after 1 s of silence.
- On PTY EOF, drops the writer handle and joins `parser_handle` before
  scheduling `prune_dead_windows()` or `remove_pane()`, ensuring buffered
  output, OSC user-var alerts, and unclosed synchronized-output frames flush
  while the pane is still registered.
- Dropping the reader on early pane removal wakes any blocked writer so
  `read_from_pane_pty()` exits promptly even under full-buffer backpressure
  without waiting for PTY EOF.

Validation on `unit/mux-pty-byte-queue` (`123b80eda`, based on `cab251610`):

- `cargo fmt --all -- --check`: clean.
- `cargo test -p mux`: 13 passed, 0 failed in both debug and release builds
  (9 new tests covering backpressure transfer, timeout and EOF wakeups, early
  reader drop, idle buffer reclamation, zero fd growth across 64 queues, EOF
  drain ordering under `ExitBehavior::Close`, `ExitBehavior::CloseOnCleanExit`
  with `prune_dead_windows()`, unclosed `?2026h` synchronized output, and
  early pane removal under backpressure without PTY EOF).
- `cargo check -p wezterm-gui -p wezterm-mux-server`: clean.
- Failing controls:
  - Removing `drop(tx)` + `parser_handle.join()` turns all 3 EOF-drain tests
    red (`0 passed; 3 failed`, printed output `""`).
  - Running the same tests on unmodified `cab251610` (`allocate_socketpair`)
    fails the fd check (`before=4, during=132`, +128 fds for 64 panes) and
    fails the `Close` and synchronized-output EOF-drain tests (`""`).
- Release-mode 128 MiB streaming comparison (7 runs, median, 128 KiB reader
  buffer, on Apple Silicon macOS):
  - 4 KiB write chunks: `PtyByteQueue` 14,233.8 MiB/s (0.008993 s) vs
    `socketpair` 4,658.0 MiB/s (0.027480 s) — 3.06x faster.
  - 64 KiB write chunks: `PtyByteQueue` 20,957.8 MiB/s (0.006108 s) vs
    `socketpair` 15,944.2 MiB/s (0.008028 s) — 1.31x faster.
  - Peak queue heap capacity observed during transfer: 1,048,576 B (exact 1 MiB).

No Lua configuration option, key assignment, or mux protocol format changes.
`mux/Cargo.toml` leaves `windows-sys` untouched so `Cargo.lock` stays minimal;
Windows and Linux compilation have not been tested locally.

An AI coding agent authored the implementation, unit tests, and microbenchmarks
and ran the automated checks on macOS. Manual live GUI/mux-server validation
has not been performed yet. No upstream submission has been made.
