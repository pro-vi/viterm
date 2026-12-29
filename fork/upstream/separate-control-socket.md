# Answer only questions on the socket that panes inherit

Every program in a pane inherits `WEZTERM_UNIX_SOCKET`, and with it the means to
close every other pane of the server, or to type into it. A script that cleans
up after itself with `wezterm cli kill-pane` does so to the terminal that it was
started in, unless it takes care to name another server in every command.

## Behavior

`separate_control_socket = true` in a unix domain gives its server a second
socket. It is off by default.

- `socket_path`, which panes inherit, answers requests that only read, such as
  those of `wezterm cli list`, `list-clients`, `get-text` and
  `get-pane-direction`. Every other request gets an error and changes nothing.
- `socket_path` with `.control` appended takes every request. `wezterm connect`
  uses it. `wezterm cli` uses it only when `WEZTERM_UNIX_SOCKET` names it.

The requests that only read are listed in `Pdu::only_reads`, so one that is
added later is refused until it is listed. `GetTlsCreds` is not on the list,
because it hands out access that is not limited; a TLS domain with
`bootstrap_via_ssh` therefore cannot get its credentials from such a server.

A script finds out whether a server has a control socket by looking for the
file. So a server without the option removes a control socket that nothing
listens on, and one that ends because `socket_path` is in use removes the
control socket that it had just made.

This prevents accidents. It is not a security boundary, since both sockets
belong to the same user, and the docs say so.

## Prerequisites

The unit is based on three others: one adds the request `ListWindowNames`, which
is on the list; one adds the check whether anything listens on a socket; and one
compares the file given with `--config-file` with the socket that was found,
where a control socket now counts as its domain's own.

## Evidence

- `cargo fmt --all -- --check` passes, and so do `cargo test` for codec, config,
  wezterm-client, wezterm, wezterm-mux-server and wezterm-mux-server-impl.
- `a_read_only_connection_gets_answers_and_no_changes`,
  `a_control_socket_file_means_that_the_server_has_one` and
  `a_config_file_never_reaches_a_server_that_it_does_not_declare` were seen to
  fail with each of seven parts of the change taken out.
- A second server on the `socket_path` of a running one, each with and without
  the option: the second exits with status 1, the first answers on every socket
  that has a file, and no other file is left.
- On a server with the option, `socket_path` refuses each of 17 commands that
  change something, and the list of panes and the text of every pane are the same
  before and after. It answers four commands that read. The `wezterm` of the
  release 20260905-195314 gets the same answers.
- In a virtual machine, on a build with this change and others, a window
  connected to such a server opens a tab, splits a pane and types, and nothing
  that it asked for was refused.

## How it was tested

An AI coding agent wrote the code and ran the checks. Only macOS was tested. No
manual test in a window is claimed.
