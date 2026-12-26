#!/usr/bin/env python3
"""A server with 500 panes. Each runs sleep, so they cost memory, files, threads and terminals but no CPU. The server has
to start them all, answer for them, take keys in one and still open and close another.

Two limits of the system come first. A Mac has 511 terminals (kern.tty.ptmx_max) for everyone, so this needs a virtual
machine of its own (--vm) where other terminals are open. And a pane takes four threads of the server, of which one process
may have kern.num_taskthreads: 16384 on a Mac with 128 GB, 2048 in a virtual machine with 8 GB. The check refuses when
either is too small for the panes alone. --panes takes a smaller number."""

import contextlib
import os
import signal
import subprocess
import time

from faultlib import HANG_MS, IN_VM, CannotRun, Check, Client, Server, output_of, threads


def body(check):
    plant, seconds = check.options.plant, check.options.seconds
    limit = int(output_of('sysctl', '-n', 'kern.num_taskthreads'))
    if check.options.panes * 4 + 20 > limit:
        raise CannotRun(f'{check.options.panes} panes need {check.options.panes * 4} threads in one process, and this '
                        f'system allows {limit}')
    with Server(check, [{'name': 'cat', 'args': ['/bin/cat'], 'count': 2},
                        {'name': 'sleep', 'args': ['/bin/sleep', '100000'], 'count': check.options.panes - 2}],
                ready_within=240) as server:
        check.note(started_in_s=round(time.monotonic() - check.begun), files=server.files(), memory_mb=server.memory_mb(),
                   threads=len(threads(server.pid)))
        cat, spare = server.running('cat')
        client = Client(server, seconds, server.running('sleep'))
        typed = subprocess.run([str(server.tool), 'type', str(server.socket), str(seconds / 3), str(cat), '20'],
                               capture_output=True, text=True, timeout=seconds + 60).stdout
        shown = [(int(row[4]) - int(row[2])) / 1000 if int(row[4]) else 20_000
                 for row in map(str.split, typed.splitlines()) if row[0] == 'k']
        check.common_damage(server, spare)
        # One more: a server that has run out of files or terminals cannot open it.
        command = ['/nowhere/no-such-program'] if plant == 'cannot-open' else ['/bin/cat']
        opened = closed = False
        with contextlib.suppress(subprocess.TimeoutExpired):
            said = server.cli('spawn', '--new-window', '--', *command).stdout.strip()
            one_more = server.panes_now().get(int(said)) if said.isdigit() else None
            opened = bool(one_more and one_more['pid'])
            if opened:
                os.kill(one_more['pid'], signal.SIGKILL)
                deadline = time.monotonic() + 10
                while not closed and time.monotonic() < deadline:
                    closed = int(said) not in server.panes_now()
        client.result()
        check.claim(shown and max(shown) <= HANG_MS,
                    f'every key showed: {len(shown)} keys, the longest {max(shown, default=0):.0f} ms (limit {HANG_MS})')
        check.claim(opened and closed, f'one more pane {"opened" if opened else "did not open"} and '
                                       f'{"closed" if closed else "did not close"}')
        check.claim_panes(server)
        check.claim_client(client)
        check.claim_jobs(server)
        if IN_VM:
            check.starved(client)


def more(parser):
    parser.add_argument('--panes', type=int, default=500)


if __name__ == '__main__':
    check = Check(__doc__, ['cannot-open'], 20, more)
    check.main(body)
