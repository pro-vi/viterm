---
tags:
  - multiplexing
---
# `mux_server_interactive_priority = true`

{{since('nightly')}}

!!! note
    This option only applies to the standalone mux server, on macOS.

When set to `true` (the default), the mux server lets the threads that a key
press passes through run ahead of ordinary programs, as an app on screen does.
Otherwise macOS gives the server the same priority as any other program, so on a
machine with more work than CPU cores each key press waits for a CPU.

This applies to:

* the main thread, and the one that waits for data from the clients
* the one that writes your input to a pane, for as long as it uses less than 5%
  of a CPU core

The programs that run in the panes keep their own priority, and so do the threads
of the server that read their output and apply it to the screen.

The server logs the numbers that macOS reports, when it starts and when this
option changes. A thread with a higher number runs first; other programs have 31.
Role 2 is that of an app on screen, and 0 is none. On macOS 26.7.1 the line is:

```
scheduling: role 2, main thread priority 46, async-io 46
```

and with `mux_server_interactive_priority = false`:

```
scheduling: role 0, main thread priority 31, async-io 31
```

In a server that `sshd` or `launchd` started, the role has no effect and the
priority is 37 instead of 46.
