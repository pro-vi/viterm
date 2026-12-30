#!/usr/bin/env python3
"""An hour of use. Twelve panes redraw a few rows twice a second; every half minute a pane opens and an older one closes, a
client comes, asks for updates and is killed, keys are typed for two seconds, and the server's open files, threads and
memory are read. Beside that one client asks from beginning to end. The first quarter of the time is compared with the
last: what the server holds may not grow. --minutes 2 shows within minutes that the check itself works."""

import contextlib
import os
import signal
import statistics
import subprocess
import time

from faultlib import HANG_MS, Check, Client, Server, cpu_seconds, threads

REDRAWING, KEPT = 12, 3
# What the last quarter may hold more than the first. A server at work varies by this much from one reading to the next.
MORE_MB, MORE_FILES, MORE_THREADS = 20, 2, 2


def one_round(check, server, number, opened, state):
    """The comings and goings of one round, and what the server holds after them."""
    said = server.cli('spawn', '--new-window', '--', str(server.tool), 'redraw', '500').stdout.strip()
    if said.isdigit():
        pid = server.panes_now().get(int(said), {}).get('pid')
        opened.append((int(said), pid))
    state['opened'] += said.isdigit()
    if len(opened) > KEPT:
        pane, pid = opened.pop(0)
        os.kill(pid, signal.SIGKILL)
        deadline = time.monotonic() + 10
        while pane in server.panes_now() and time.monotonic() < deadline:
            time.sleep(0.2)
        state['closed'] += pane not in server.panes_now()
    other = Client(server, 100_000, server.running('redraw'))
    time.sleep(1)
    if check.options.plant == 'client-stays':
        state['stayed'].append(other)
    else:
        other.process.kill()
        other.process.wait()
    typed = subprocess.run([str(server.tool), 'type', str(server.socket), '2', str(server.running('cat')[0]), '20'],
                           capture_output=True, text=True, timeout=60).stdout
    keys = [(int(row[4]) - int(row[2])) / 1000 if int(row[4]) else 20_000
            for row in map(str.split, typed.splitlines()) if row[0] == 'k']
    longest = server.trace.longest_us / 1000
    server.trace.longest_us = 0
    state['longest_job'] = max(state['longest_job'], longest)
    return {'round': number, 'at_s': round(time.monotonic() - check.begun), 'files': sum(server.files().values()),
            'threads': len(threads(server.pid)), 'memory_mb': server.memory_mb(), 'load': check.loads[-1],
            'key_longest_ms': round(max(keys, default=20_000)), 'keys': len(keys), 'longest_job_ms': round(longest, 1)}


def body(check):
    o = check.options
    config = 'automatically_reload_config = false,'
    panes = [{'name': 'cat', 'args': ['/bin/cat'], 'count': 2},
             {'name': 'redraw', 'args': ['TOOL', 'redraw', '500'], 'count': REDRAWING}]
    if o.plant == 'lines-kept':
        config += ' scrollback_lines = 100000000,'
        panes.append({'name': 'lines', 'args': ['TOOL', 'lines', '5000']})
    with Server(check, panes, config=config) as server:
        seconds, every = o.minutes * 60, min(30, o.minutes * 60 / 12)
        client = Client(server, seconds, server.running('redraw'), gap_ms=50)
        begun, rounds, opened = time.monotonic(), [], []

        def used():
            own = os.times()
            return cpu_seconds(server.pid), sum(cpu_seconds(entry['pid']) for entry in server.before.values()), sum(own[:4])
        first_used = used()
        state = {'opened': 0, 'closed': 0, 'stayed': [], 'longest_job': 0}
        try:
            while client.asking() and server.process.poll() is None:
                check.must_be_awake()
                check.loads.append(os.getloadavg()[0])
                with contextlib.suppress(subprocess.TimeoutExpired):
                    rounds.append(one_round(check, server, len(rounds), opened, state))
                    check.say(rounds[-1])
                if len(rounds) == 4:
                    check.common_damage(server, server.running('cat')[1])
                time.sleep(max(0, min(begun + len(rounds) * every, client.ends) - time.monotonic()))
        finally:
            for other in state['stayed']:
                other.process.kill()
                other.process.wait()
        lasted = time.monotonic() - begun
        check.note(cores_used_by_the_server_the_programs_in_it_and_this_check=[
            round((after - before) / lasted, 3) for after, before in zip(used(), first_used)])
        client.result()
        server.trace.longest_us = max(server.trace.longest_us, int(state['longest_job'] * 1000))
        check.record['rounds'] = rounds
        quarter = max(1, len(rounds) // 4)
        # The first round still opens what the others replace.
        first, last = rounds[KEPT:KEPT + quarter], rounds[-quarter:]
        for what, label, limit in (('memory_mb', 'memory in MB', MORE_MB), ('files', 'open files', MORE_FILES),
                                   ('threads', 'threads', MORE_THREADS)):
            before, after = (statistics.median([row[what] or 0 for row in rows] or [0]) for rows in (first, last))
            check.claim(before and after - before <= limit, f'{label}: {before:.0f} in the first quarter, {after:.0f} in '
                                                            f'the last (at most {limit} more)')
        slowest = max((row['key_longest_ms'] for row in rounds), default=20_000)
        check.claim(sum(row['keys'] for row in rounds) >= 10 * len(rounds) > 0 and slowest <= HANG_MS,
                    f'every key showed: {sum(row["keys"] for row in rounds)} keys, the longest {slowest} ms '
                    f'(limit {HANG_MS})')
        check.claim(state['opened'] == len(rounds) and state['closed'] == max(0, len(rounds) - KEPT),
                    f'{state["opened"]} panes opened and {state["closed"]} closed in {len(rounds)} rounds')
        check.claim(client.requests and (client.requests[-1][2] - client.requests[0][1]) / 1e6 > 0.98 * seconds,
                    f'it lasted {o.minutes:g} minutes')
        check.claim_panes(server)
        check.claim_client(client)
        check.claim_jobs(server)


def more(parser):
    parser.add_argument('--minutes', type=float, default=60)


if __name__ == '__main__':
    check = Check(__doc__, ['client-stays', 'lines-kept'], 20, more)
    check.main(body)
