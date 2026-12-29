# Refuse a server that the file given with --config-file does not declare

`wezterm --config-file FILE cli` took its server from `WEZTERM_UNIX_SOCKET`, or
from the first GUI that it found, and read FILE only afterwards, for `spawn`
and `proxy`. A script that starts a server of its own and names its config file
in every command reaches that server only if the variable is unset. Run from a
pane it inherits the variable, and a script that cleaned up after itself so
closed the tabs of the terminal that it ran in.

## Behavior

A config file on the command line is loaded before the server is chosen. If it
sets `unix_domains` and the server found is the socket of none of them, the
command exits with status 1, names both, and connects to nothing. An empty
`unix_domains` declares no server, so every server found is refused. A file that
does not load is refused as well. A server that comes from the file itself is
used as before. Without `--config-file` nothing changes, and `--skip-config`
keeps the way to name a server by the variable alone.

`unix_domains` is now unset unless a config sets it, as `ssh_domains` is, so
that a file that declares the default domain can be told from one that declares
none. `Config::unix_domains()` returns the domains that apply.

## Evidence

- `cargo fmt --all -- --check` passes, and so do `cargo test` for config,
  wezterm-client, wezterm, wezterm-mux-server and wezterm-mux-server-impl.
- `a_config_file_never_reaches_a_server_that_it_does_not_declare` runs the
  command against sockets of its own. It was seen to fail with the check left
  out, with only the first domain counted, with a file that does not load
  accepted, with the default domain counted as declared, and with an empty
  `unix_domains` taken for one that is not set.
- Two servers, and a list and a close of every pane with the variable of the
  one and the config file of the other: before, all four panes of the first
  server were closed; now none is.

## How it was tested

An AI coding agent wrote the code and ran the checks. Only macOS was tested.
