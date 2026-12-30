#!/usr/bin/env python3
"""What a fixed CPU job in a pane, and somebody who types, get from one server and from another.

Both servers run at once, each with the same panes and a job of its own, and only one of them has work at a time: in the
order this one, the other, the other, this one, so that the machine's own load falls on both alike. A slice is counted once
its server has settled, and the next one starts when that server has caught up. First keys are typed into each server for a
while. The panes either print without a pause, or --updates of them a second are redrawn, with a few lists of all panes a
second, as with many programs at work. The check decides only that no pane is lost; the comparison is for people. Runs with
the same two servers and panes add up in server-turns.jsonl in the output folder."""

import contextlib
import hashlib
import json
import math
from pathlib import Path
import subprocess
import time

from faultlib import CannotRun, Check, Client, Server, loss, threads

WORK_SLOT, WORK_THREADS, SETTLE_S, LISTS = 1, 4, 0.25, 5
# A server has caught up when it uses less than this much of a core; one that has not after some seconds never will.
QUIET, CATCH_UP_S = 0.1, 8
# What a slice takes beyond its counted time at a load average of 160, after a pause in printing and in redraws.
AFTER_PRINTING_S, AFTER_REDRAWS_S = 0.9, 0.4


def type_keys(check, server, name):
    seconds, pane = check.options.seconds, server.running('cat')[0]
    with check.printing(server, seconds):
        said = subprocess.run([str(server.tool), 'type', str(server.socket), str(seconds), str(pane), '20'],
                              stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=seconds + 60).stdout
    rows = [list(map(int, line.split()[2:])) for line in said.splitlines() if line.startswith('k ')]
    times = {what: sorted((row[place] - row[0]) / 1000 if row[place] else 20_000 for row in rows)
             for what, place in (('reply', 1), ('shown', 2))}
    check.note(**{f'{name}_keys': {'keys': len(rows), 'without': sum(not row[2] for row in rows), **{
        f'{what}_{part}_ms': round(each[min(len(each) - 1, int(len(each) * share))], 1)
        for what, each in times.items() if each for part, share in (('p50', .5), ('p95', .95), ('longest', 1))}}})
    check.record[f'{name}_key_rows'] = rows


def caught_up(server):
    """How long the server went on working after its panes had stopped, and the CPU seconds that took."""
    begun, first = time.monotonic(), server.cpu()[1]
    before = first
    while time.monotonic() - begun < CATCH_UP_S:
        time.sleep(0.1)
        now = server.cpu()[1]
        if now - before < QUIET * 0.1:
            break
        before = now
    return time.monotonic() - begun, now - first


def seconds_of_turns(o):
    return o.turns * 4 * (o.slice + (AFTER_REDRAWS_S if o.updates else AFTER_PRINTING_S))


def compare(check, servers, turns):
    """The job's pieces in a second beside each server, slice by slice, and what else each used."""
    names, kind = list(servers), 'printing'
    speeds, used = [], {name: [0.0] * 8 for name in names}
    slice_s = check.options.slice
    with contextlib.ExitStack() as stack:
        for server in servers.values():
            client = Client(server, 100_000, server.running(kind), gap_ms=20, give_up=1000)
            stack.callback(lambda process: (process.kill(), process.wait()), client.process)
            if check.options.updates:
                lister = subprocess.Popen([str(server.tool), 'lists', str(server.socket), str(LISTS),
                                           str(server.home / 'board')], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL)
                stack.callback(lambda process: (process.kill(), process.wait()), lister)
        with check.printing(servers[names[0]], seconds_of_turns(check.options), servers[names[1]]):
            servers[names[0]].board[0] = 0
            time.sleep(1)
            for number in range(turns * 4):
                name = names[0] if number % 4 in (0, 3) else names[1]
                server, other = servers[name], servers[names[name == names[0]]]
                server.board[0] = 1
                time.sleep(SETTLE_S)
                before, idle = server.cpu(kind, 'work'), other.cpu()[1]
                begun, done = time.monotonic(), server.board[WORK_SLOT]
                time.sleep(slice_s)
                took, pieces = time.monotonic() - begun, server.board[WORK_SLOT] - done
                after, idle = server.cpu(kind, 'work'), other.cpu()[1] - idle
                server.board[0] = 0
                late, more = caught_up(server)
                speeds.append(pieces / took)
                for place, each in enumerate((took, *(b - a for a, b in zip(before, after)), idle, late, more)):
                    used[name][place] += each
                if server.process.poll() is not None:
                    server.must_run()
    found = [math.log((a + d) / (b + c)) for a, b, c, d in zip(*[iter(speeds)] * 4) if a + d and b + c]
    pieces = {names[0]: [speeds[i] for i in range(len(speeds)) if i % 4 in (0, 3)],
              names[1]: [speeds[i] for i in range(len(speeds)) if i % 4 in (1, 2)]}
    slices = turns * 2
    check.note(**{f'{name}_slices': {
        'job_pieces_per_s': round(sum(pieces[name]) / slices), **{
            f'cores_of_{what}': round(part / each[0], 3) for what, part in zip(
                ('main_thread', 'server', 'printing_programs', 'job', 'the_other_server'), each[1:6])},
        'caught_up_after_s': round(each[6] / slices, 2), 'cpu_s_of_that': round(each[7] / slices, 3)}
        for name, each in used.items()})
    check.record['speeds'] = speeds
    return found


def body(check):
    o = check.options
    count = o.printing or 10
    program = ['TOOL', 'redraw', round(count * 1000 / o.updates), 'BOARD'] if o.updates else ['TOOL', 'flood', 'BOARD']
    panes = [{'name': 'printing', 'args': program, 'count': count, 'tab': True},
             {'name': 'cat', 'args': ['/bin/cat'], 'count': 1, 'tab': True},
             {'name': 'work', 'args': ['TOOL', 'work', 'BOARD', WORK_SLOT, WORK_THREADS], 'tab': True}]
    against = o.against.resolve()
    check.room_for(2 * o.seconds + seconds_of_turns(o))
    with Server(check, panes, slow_ms=20) as this, Server(
            check, panes, slow_ms=20, binary=against, cli=against.parent / 'wezterm', role=o.against_role,
            label='-other') as other:
        servers = {'this': this, 'other': other}
        check.note(main_thread_priorities={name: threads(server.pid)[0][1] for name, server in servers.items()})
        for name in (('this', 'other') if int(time.time()) % 2 else ('other', 'this')) if o.seconds else ():
            type_keys(check, servers[name], name)
            caught_up(servers[name])
        if o.turns:
            found = compare(check, servers, o.turns)
            check.must_be_awake()
            kept = check.output / 'server-turns.jsonl'
            key = [hashlib.sha256(path.read_bytes()).hexdigest() for path in (o.server, against)] + [
                o.role, o.against_role, count, o.updates]
            with kept.open('a') as file:
                file.write(json.dumps({'run': check.run, 'key': key, 'slice_s': o.slice, 'turns': found}) + '\n')
            found = [turn for line in kept.read_text().splitlines() for entry in [json.loads(line)] if entry['key'] == key
                     for turn in entry['turns']]
            if len(found) < 5:
                raise CannotRun('too few turns to compare')
            mean, least, most = loss(found)
            check.note(job=f'beside this server it does {-mean:+.1%} against the other, 95% between {-most:+.1%} and '
                           f'{-least:+.1%}, in {len(found)} turns')
        for name, server in servers.items():
            check.record[f'{name}_lock_holders'] = server.lock_holders()
            check.note(**{f'{name}_longest_job_ms': server.trace.longest_us / 1000})
            check.claim_panes(server)


def more(parser):
    parser.add_argument('--against', type=Path, required=True, help='the other wezterm-mux-server, with wezterm beside it')
    parser.add_argument('--against-role', type=int, choices=[0, 2], help='give the other server this role from outside')
    parser.add_argument('--turns', type=int, default=24, help='turns of four slices for the job; 0 leaves it out')
    parser.add_argument('--slice', type=float, default=0.5, help='seconds in which a slice is counted; longer ones are not less noisy')
    parser.add_argument('--printing', type=int, help='panes that print or redraw in each server (default 10)')
    parser.add_argument('--updates', type=float, default=0, help='redraws a second, all panes together, instead of printing')


if __name__ == '__main__':
    check = Check(__doc__, [], 20, more)
    check.main(body)
