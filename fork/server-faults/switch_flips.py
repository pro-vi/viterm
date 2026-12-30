#!/usr/bin/env python3
"""The switch of the server's raise is flipped ten times, in each of the two ways it can be flipped in a running server: the
option mux_server_interactive_priority in a config file that the server reloads, and the role of the process, set from
outside. After every flip the main thread and async-io's thread must have the priority that belongs to it, and the programs
in the panes must keep theirs."""

import time

from faultlib import PRIO_DARWIN_ROLE, SYSTEM, Check, Client, Server, threads

FLIPS, RAISED, ORDINARY = 10, 46, 31  # as macOS 26.7.1 gives them to a server that a person's shell started
OPTION = 'automatically_reload_config = true, mux_server_interactive_priority = {},'


def priorities(server):
    """Of the main thread and of async-io's. A thread that lends or borrows a priority shows that for a moment."""
    found = threads(server.pid)
    return found[0][1] if found else None, next((priority for name, priority, _ in found if name == 'async-io'), None)


def flip(server, check, number, way):
    """Flips the switch once; the state that was reached, the one that belongs to the switch, and the time it took."""
    on = number % 2 == 1  # the server starts raised, so that the first flip takes the raise back
    wanted = RAISED if on else ORDINARY
    begun = time.monotonic()
    if not (check.options.plant == 'missed-flip' and number == 4):
        if way == 'option':
            server.write_config(OPTION.format('true' if on else 'false'))
        else:
            server.role(2 if on else 0)
    while time.monotonic() - begun < 15:
        main, reactor = priorities(server)
        if main == reactor == wanted:
            break
        time.sleep(0.02)
    return {'way': way, 'on': on, 'main': main, 'async_io': reactor, 'ms': round((time.monotonic() - begun) * 1000),
            'reached': main == reactor == wanted}


def body(check):
    with Server(check, [{'name': 'cat', 'args': ['/bin/cat'], 'count': 8}], config=OPTION.format('true')) as server:
        start = priorities(server)
        cats = server.running('cat')
        programs = [server.before[pane]['pid'] for pane in cats]
        client = Client(server, check.options.seconds, cats[1:])
        found, begun = [], time.monotonic()
        for way in ('option', 'role'):
            for number in range(FLIPS):
                found.append(flip(server, check, number, way))
                server.must_run()
                if len(found) == FLIPS:
                    check.common_damage(server, cats[0])
                # Spread over the client's time, so that it asks before, during and after every flip.
                time.sleep(max(0, begun + len(found) * check.options.seconds / (2 * FLIPS + 1) - time.monotonic()))
        client.result()
        check.record['flips'] = found
        check.claim(start == (RAISED, RAISED), f'the server starts raised: main thread {start[0]}, async-io {start[1]}')
        for way in ('option', 'role'):
            flips = [entry for entry in found if entry['way'] == way]
            check.claim(all(entry['reached'] for entry in flips),
                        f'{sum(entry["reached"] for entry in flips)} of {FLIPS} flips by {way} were carried out, the '
                        f'slowest in {max(entry["ms"] for entry in flips)} ms')
        roles = {(SYSTEM.getpriority(PRIO_DARWIN_ROLE, pid), threads(pid)[0][1]) for pid in programs[1:]}
        check.claim(roles == {(0, ORDINARY)}, f'the programs in the panes keep role and priority: {sorted(roles)}')
        check.claim_panes(server)
        check.claim_client(client)
        check.claim_jobs(server)


if __name__ == '__main__':
    check = Check(__doc__, ['missed-flip'], 21)
    check.main(body)
