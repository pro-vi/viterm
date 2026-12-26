#!/usr/bin/env python3
"""The thread that looks programs up crashes halfway. After such a thread has asked for a program's path, its next reading
of the clock fails; the standard library unwraps that result, so the thread panics inside the server's own code, once the
lookup has begun. Nothing may be lost by it, and the pane whose lookup it was must be looked up again: every shell gets
another program afterwards, and the server has to show it.

A lookup on the main thread is left alone: a panic there ends the server by design. The fault needs no change in the
server. It works on any build that makes its lookups on another thread, whether that thread lives for one lookup or for all."""

import contextlib
import os
import signal
import subprocess
import time

from faultlib import Check, Client, Server, children
from lookup_exit import in_front, look_up

SHELLS, CRASHES = 6, 3


def body(check):
    plant = check.options.plant
    with Server(check, [
            {'name': 'shell', 'args': ['TOOL', 'shell', 'HOME/guest-a', 'HOME/guest-b'], 'count': SHELLS},
            {'name': 'cat', 'args': ['/bin/cat'], 'count': 2}]) as server:
        shells = server.running('shell')
        client = Client(server, check.options.seconds, shells + server.running('cat')[1:])
        lookups = server.trace.lookups
        if plant != 'nothing-crashes':
            server.trace.crash_lookup = CRASHES
        look_up(server, lambda: server.trace.crashed >= CRASHES or not client.asking())
        check.common_damage(server, server.running('cat')[0])
        for pane in shells:
            for guest in children(server.before[pane]['pid']):
                os.kill(guest.pid, signal.SIGKILL)
        if plant == 'lookups-stop':
            # What a server does whose only lookup thread is gone: it answers, with what it knew before.
            server.trace.hold_lookup_ms = 600_000
        look_up(server, lambda: not client.asking())
        client.result()
        panics = server.log.read_text().count(' panicked at ')
        check.claim(server.trace.crashed == CRASHES and panics >= CRASHES,
                    f'{server.trace.crashed} of {CRASHES} lookups crashed, of {server.trace.lookups - lookups}; the '
                    f'server logged {panics} panics')
        now = check.claim_panes(server)
        deadline, right = time.monotonic() + 10, {}
        while now and len(right) < SHELLS and time.monotonic() < deadline:
            truth = in_front(server, shells)
            with contextlib.suppress(subprocess.TimeoutExpired):
                now = server.panes_now(5)
            right = {pane: name for pane, name in truth.items() if now.get(pane, {}).get('title') == name}
        check.claim(len(right) == SHELLS, f'{len(right)} of {SHELLS} shells show the program they got after the crashes')
        check.claim_client(client)
        check.claim_jobs(server)


if __name__ == '__main__':
    check = Check(__doc__, ['nothing-crashes', 'lookups-stop'], 20)
    check.main(body)
