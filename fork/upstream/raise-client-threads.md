# client: raise the threads of a mux connection on macOS

## Problem

A key typed in a window that is attached to a mux server needs one more thread
of the GUI besides its main one: the thread of the connection, which writes the
request and reads the reply. That thread shares the wait for the socket with the
thread that async-io starts. In the app in front, the main thread runs at
priority 47 (macOS 26.7.1). Those two run at 31, like any ordinary thread, so on
a machine with more work than cores the window waits for each of them to get a
CPU.

## Change

Both threads join the user-interactive class, which the main thread already has.
macOS combines the class with the role of the app, so both run at 47 while the
app is in front, and at 46 or below behind another app (macOS 26.7.1).

- `promise/src/priority.rs` (new): `raise_this_thread()` sets the class of the
  calling thread. `raise_reactor_thread()` does the same for async-io's thread.
  Each returns the priority that the kernel then reports, or the error. On other
  systems they do nothing.
- `wezterm-client/src/client.rs`: the thread of a connection calls both before
  it starts to serve the connection. A command such as `wezterm cli`, whose
  connection belongs to no domain, does not.

async-io (2.6.0) starts its thread itself and gives no handle to it. It calls
the waker of a timer on the thread that drives the reactor, so the waker can
raise that thread. A thread in `block_on` drives the reactor too and can take
the wake. The waker checks the name of its thread, and another timer is set if
it is the wrong one.

The next timer has to come soon. A thread in `block_on` that has taken a wake
which was not its own leaves the reactor to async-io's thread, but only until
its own next wake. With a message every 5 ms, timers 1 ms apart reached
async-io's thread within 3 tries (460 raises). When the delay doubled after each
try, they stopped reaching it.

## Evidence

All on macOS 26.7.1 with 18 cores, unless stated.

- **Time of a request and its reply through these threads.** A small program with
  the thread layout of the window: a raised main thread sends a request to a
  thread in `block_on`, which writes it to a socket and reads the reply. The
  process has the role of the app in front, and the far end is raised, so only
  the threads of this change differ. About 900 requests per run, three runs each
  in turns, load average 145 to 191:

  | | p50 | p95 | p99 | longest |
  |---|---|---|---|---|
  | as today | 0.33 to 2.07 ms | 4.9 to 15.0 ms | 10.2 to 24.7 ms | 48.1 ms |
  | both raised | 0.07 to 0.08 ms | 0.11 ms | 0.13 to 0.43 ms | 0.6 ms |

  This is a model. The gain for a key typed in a window was not measured.
- **In a window.** Not checked on a build of this change alone: which priority the two
  threads get in a real window is still to be read.
- **Reaching async-io's thread.** 2,400 raises, with no other thread in
  `block_on`, with idle ones, and with one that is busy in five ways: all
  succeeded, the longest after 186 ms (load average 147 to 178). Without a busy
  one the median was 1.3 to 1.4 ms.
- **Tests.** `cargo test -p promise` runs 3 tests, and the client's library runs
  1; all pass, and so does `cargo fmt --all -- --check`. The tests read the class
  of each thread, because a test process has no role and stays at priority 31.
  The `promise` tests ask the kernel for it. One of them raises async-io's thread
  while another thread in `block_on` answers a socket.
- **Planted defects.** 15, one at a time, each caught. In `promise`: async-io's
  thread not raised; the caller raised instead; the default class set; the class
  below set; no second try; any thread that takes the wake raised; a refusal
  ignored; the priority not read; no limit on the wait; a delay that doubles. In
  the client: the call left out; a connection without a domain raised; either
  thread left out; only the first connection raised.

## Not covered

- For an SSH domain, a key also passes through the session thread of
  `wezterm-ssh`, which keeps its priority.
- For a unix domain with `proxy_command`, a key also passes through that command,
  a process of its own at ordinary priority.
- The server's threads are not changed here.
- If async-io renames its thread, each new connection waits 5 seconds for wakes
  that miss, logs a warning, and leaves that thread as it is today. The tests of
  both crates fail in that case.

## How this was made

An AI coding agent (Claude Opus 5.6, in Claude Code) wrote the change, its tests
and this text, and took the measurements above. The person who submits it has
not tested it by hand yet.
