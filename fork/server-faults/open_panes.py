#!/usr/bin/env python3
"""Panes open, one after the other, while a client asks. The server starts a pane's program on its main thread and waits
there until the new process has replaced itself by that program, and a new process waits for a CPU like any other; meanwhile
no key of any pane gets through. With --against the panes open in another server in turn with this one, for comparison only:
the check decides about this one.

One server:            open_panes.py --server DIR/wezterm-mux-server --output OUT --opens 40
Two servers in turn:   the same with --against OTHER/wezterm-mux-server, and with --against-role 2 if that build does not
                       raise itself. A wezterm of the same build must lie beside each server.
The wait comes and goes with the state of the machine: 40 panes in a minute can all open within 13 ms, and some minutes later
one takes over a second. So --opens 250 --every 4, half an hour for two servers, says more than many runs of a minute.
In the result, a row holds the longest job while that pane opened, then in ms: from the call to fork until the child ran,
from there until it asked for its program, and until the main thread knew that it had it; the time and the load. The check
exits with 0 only if no job of this server took over 100 ms."""

import contextlib
import os
from pathlib import Path
import signal
import time

from faultlib import CannotRun, Check, Client, Server, load


def open_one(server, program):
    """What the main thread's longest job took in the time in which a pane opened, and the parts of the start, in ms."""
    trace = server.trace
    trace.longest_us = trace.fork_called = 0
    said = server.cli('spawn', '--new-window', '--', *program).stdout.strip()
    if not said.isdigit():
        raise CannotRun('no pane opened')
    job = trace.longest_us / 1000
    marks = [trace.fork_called, trace.child_ran, trace.child_asked, trace.child_replaced]
    parts = [round((after - before) / 1000, 1) if before and after else None for before, after in zip(marks, marks[1:])]
    pid = server.panes_now()[int(said)]['pid']
    with contextlib.suppress(ProcessLookupError):
        os.kill(pid, signal.SIGKILL)
    return [round(job, 1), *parts, time.strftime('%H:%M:%S'), load()]


def body(check):
    o = check.options
    with contextlib.ExitStack() as stack:
        panes = [{'name': 'cat', 'args': ['/bin/cat'], 'count': 4}]
        servers = {'this': stack.enter_context(Server(check, panes))}
        if o.against:
            against = o.against.resolve()
            servers['other'] = stack.enter_context(Server(check, panes, binary=against, cli=against.parent / 'wezterm',
                                                          role=o.against_role, label='-other'))
        client = Client(servers['this'], o.opens * o.every * len(servers), servers['this'].running('cat'), gap_ms=20)
        if o.plant:
            check.common_damage(servers['this'], servers['this'].running('cat')[1])
        found = {name: [] for name in servers}
        for number in range(o.opens):
            for name in sorted(servers, reverse=number % 2):
                begun = time.monotonic()
                found[name].append(open_one(servers[name], ['/bin/cat'] if o.cat else [str(servers[name].tool), 'redraw', '500']))
                time.sleep(max(0, begun + o.every - time.monotonic()))
        for name, rows in found.items():
            jobs = sorted(row[0] for row in rows)
            longest = max(rows, key=lambda row: row[0])
            check.note(**{f'{name}_server': {
                'opened': len(rows), 'longest_job_p50_ms': jobs[len(jobs) // 2], 'longest_job_p90_ms': jobs[len(jobs) * 9 // 10],
                'longest_job_ms': jobs[-1], 'over_50_ms': sum(job > 50 for job in jobs),
                'over_100_ms': sum(job > 100 for job in jobs), 'median_parts_ms': dict(zip(
                    ('until_the_child_ran', 'until_it_asked_for_its_program', 'until_it_had_it'),
                    [sorted(row[part] or 0 for row in rows)[len(rows) // 2] for part in (1, 2, 3)])),
                'the_longest_with_its_parts_ms': longest}})
            check.record[f'{name}_rows'] = rows
        servers['this'].trace.longest_us = int(max(row[0] for row in found['this']) * 1000)
        check.claim_panes(servers['this'])
        check.claim_client(client.result())
        check.claim_jobs(servers['this'])


def more(parser):
    parser.add_argument('--opens', type=int, default=40, help='panes to open in each server')
    parser.add_argument('--every', type=float, default=0.7, help='seconds from one to the next')
    parser.add_argument('--cat', action='store_true', help='open /bin/cat, a program of the system, instead of one of ours')
    parser.add_argument('--against', type=Path, help='another wezterm-mux-server, with wezterm beside it')
    parser.add_argument('--against-role', type=int, choices=[0, 2], help='give the other server this role from outside')


if __name__ == '__main__':
    check = Check(__doc__, [], 20, more)
    check.main(body)
