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
* the main thread of the program in front in the pane that you type into, until the
  focus moves to another pane, you close the window or type into another program

If the command in front consists of several programs, only the first one counts: for
`git commit` that is `git`, not the editor that it opens. A program that runs as
another user, such as `sudo`, stays as it is. Text that `wezterm cli send-text` sends
to a pane does not count as typing.

All other programs in the panes keep their own priority, also those that the program
in front starts, such as a build. So do the threads of the server that read their
output and apply it to the screen.

The server logs the numbers that macOS reports, when it starts and when this
option changes. A thread with a higher number runs first; ordinary programs have 31.
Role 2 is that of an app on screen, and 0 is none. On macOS 26.7.1 the line is:

```
scheduling: role 2, main thread priority 46, async-io 46
```

and with `mux_server_interactive_priority = false`:

```
scheduling: role 0, main thread priority 31, async-io 31
```

In a server that `sshd` or `launchd` started, the role has no effect, the priority
is 37 instead of 46, and no program is raised.
