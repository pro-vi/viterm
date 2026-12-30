#!/bin/bash
# checks-vm run --timeout 180 -- fork/gui-update-probe/run.sh transport /absolute/path/to/wezterm-gui
# Run each case in a fresh directory. Inputs must be disposable and synthetic.
# Run the complete application checks with "acceptance GUI --help" for inputs.
# Acceptance measures each paced mode in six rounds, reversing the order
# between paired rounds. It checks all timing reports in the same run.
# All deferred-* probes need the guest fixture in hold_ack.rs.
set -euo pipefail
[ "$#" -ge 2 ] || { echo 'usage: run.sh CASE GUI [OTHER_GUI]' >&2; exit 2; }
[ "${CHECKS_VM:-}" = 1 ] || { echo 'use checks-vm' >&2; exit 2; }
here="$(cd "$(dirname "$0")" && pwd)"
unset WEZTERM_PANE WEZTERM_UNIX_SOCKET WEZTERM_CONFIG_FILE WEZTERM_CLIENT_PASSIVE_ATTACH
export PYTHONDONTWRITEBYTECODE=1
case "$1" in
  integrated|acceptance) exec /usr/bin/python3 -B "$here/suite.py" "$@" ;;
  *) exec /usr/bin/python3 -B "$here/probe.py" "$@" ;;
esac
