#!/usr/bin/env python3
"""Programs exit while the server looks them up. The server asks the kernel for the path and the folder of the program in
front of each terminal; here that program is killed, and collected by its parent, after the lookup has begun: every other
time before the first question, else between the two. First programs that a shell started, whose panes must stay and show
the shell's next program; then the program that a pane was opened with, whose pane must close."""

import contextlib
import subprocess
import time

from faultlib import Check, Client, Server, children

SHELLS, OWNERS, EXITS = 6, 4, 40


def in_front(server, panes):
    """The name of the program that each shell runs now, as the kernel tells it."""
    return {pane: info.name.decode() for pane in panes for info in children(server.before[pane]['pid'])}


def look_up(server, until):
    """Every pane list makes the server look up the programs whose answer has expired."""
    while not until() and server.process.poll() is None:
        with contextlib.suppress(subprocess.TimeoutExpired):
            server.list(5)
        time.sleep(0.1)


def body(check):
    plant = check.options.plant
    with Server(check, [{'name': 'shell', 'args': ['TOOL', 'shell', 'HOME/guest-a', 'HOME/guest-b'], 'count': SHELLS},
                        {'name': 'owner', 'args': ['HOME/owner', 'visitor'], 'count': OWNERS}, {'name': 'cat', 'args': ['/bin/cat'], 'count': 2}]) as server:
        shells, owners = server.running('shell'), server.running('owner')
        client = Client(server, check.options.seconds, shells + server.running('cat')[1:])
        lookups = server.trace.lookups

        def all_exited(name, count):
            """Whether so many programs whose name begins like this have exited, or the client has no time left."""
            if plant != 'nothing-exits':
                server.trace.visitor = name
                server.trace.exit_in_lookup = count
            wanted = server.trace.exited + count
            return lambda: server.trace.exited >= wanted or not client.asking()
        look_up(server, all_exited(b'guest-', EXITS))
        check.common_damage(server, server.running('cat')[0])
        if plant == 'stuck-lookup':
            server.trace.hold_lookup_ms = 60_000
        look_up(server, all_exited(b'owner', OWNERS))
        look_up(server, lambda: not client.asking())
        client.result()
        check.claim(server.trace.exited == EXITS + OWNERS,
                    f'{server.trace.exited} of {EXITS + OWNERS} programs exited during their lookup, '
                    f'of {server.trace.lookups - lookups} lookups')
        now = check.claim_panes(server, closed=owners)
        # The names come from lookups, so a pane that shows its shell's present program was looked up again since.
        deadline, right = time.monotonic() + 10, {}
        while now and len(right) < SHELLS and time.monotonic() < deadline:
            truth = in_front(server, shells)
            with contextlib.suppress(subprocess.TimeoutExpired):
                now = server.panes_now(5)
            right = {pane: name for pane, name in truth.items() if now.get(pane, {}).get('title') == name}
        check.claim(len(right) == SHELLS, f'{len(right)} of {SHELLS} shells show the program they run now')
        check.claim_client(client)
        check.claim_jobs(server)


if __name__ == '__main__':
    check = Check(__doc__, ['nothing-exits', 'stuck-lookup'], 20)
    check.main(body)
