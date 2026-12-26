#!/usr/bin/env python3
"""Ten panes print without a pause while another is typed in and a fixed CPU job runs in one more, all of them tabs of one
window, because such panes share one copy of the settings.

First every key must show within a second, no other client may hang and no main-thread job may take long. Then the server's
raise is taken back and given again from outside, in slices of half a second, while a client goes on asking, and the job's
pieces of equal work are counted in each: with the raise it may do at most 10% less. The machine's own load moves the count
from one slice to the next, by up to ten times, so the check compares neighbours, in the order on, off, off, on, and holds
only once the whole 95% range is under the limit. One run is seldom enough for that. Runs of the same server with as many
panes add up: what each found is kept in job-turns.jsonl in the output folder."""

import hashlib
import json
import math
import os
import subprocess
import time

from faultlib import HANG_MS, Check, Client, Server, loss

WORK_SLOT, WORK_THREADS, LOSS, SLICE_S, SETTLE_S = 1, 4, 0.10, 0.5, 0.05


def type_keys(check, server, seconds):
    cat, spare = server.running('cat')
    typist = subprocess.Popen([str(server.tool), 'type', str(server.socket), str(seconds), str(cat), '20'],
                              stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, text=True)
    client = None if check.options.one_client else Client(server, seconds, server.running('printing'), gap_ms=20)
    time.sleep(seconds / 3)
    check.common_damage(server, spare)
    try:
        said = typist.communicate(timeout=seconds + 45)[0]
    except subprocess.TimeoutExpired:
        typist.kill()
        said = typist.communicate()[0]
    if client:
        client.result()
    rows = [list(map(int, line.split()[1:])) for line in said.splitlines() if line.startswith('k ')]
    # A key that never showed counts as the time that was waited for it.
    shown = sorted((row[3] - row[1]) / 1000 if row[3] else 20_000 for row in rows)
    if shown:
        check.note(keys=len(shown), key_p50_ms=shown[len(shown) // 2], key_p95_ms=shown[len(shown) * 95 // 100],
                   key_longest_ms=shown[-1])
    check.record['typed'] = rows
    check.claim(len(shown) >= 3 * seconds and shown[-1] <= HANG_MS,
                f'every key showed: {len(shown)} keys, the longest {shown[-1] if shown else math.inf:.0f} ms '
                f'(limit {HANG_MS})')
    return client


def compare_job(check, server, turns):
    """How much faster the job is with the raise than without, as a logarithm, for each turn of four slices."""
    def cpu():
        return server.cpu('printing', 'work')
    slices, used = [], {True: [0.0] * 5, False: [0.0] * 5}  # seconds, and what cpu() counts
    with check.printing(server, turns * 4 * (SLICE_S + SETTLE_S)):
        # What the raised threads work for. It waits as long as a server without its raise takes to answer.
        client = Client(server, 1000, server.running('printing'), gap_ms=20, give_up=1000)
        time.sleep(1)
        for number in range(turns * 4):
            on = number % 4 in (0, 3)
            server.role(2 if on or check.options.never_flip else 0)
            if check.options.plant == 'job-loses':
                server.board[WORK_SLOT + 1] = 50 if on else 0
            time.sleep(SETTLE_S)
            before = cpu()
            begun, done = time.monotonic(), server.board[WORK_SLOT]
            time.sleep(SLICE_S)
            took = time.monotonic() - begun
            slices.append((server.board[WORK_SLOT] - done) / took)
            for place, more in enumerate((took, *(after - first for after, first in zip(cpu(), before)))):
                used[on][place] += more
        client.process.kill()
        client.process.wait()
    server.role(2)
    found = [math.log((a + d) / (b + c)) for a, b, c, d in zip(*[iter(slices)] * 4) if a + d and b + c]
    cores = {state: [round(each / seconds, 3) for each in rest] for state, (seconds, *rest) in used.items()}
    check.note(job_pieces_per_s=[round(speed) for speed in slices], cores_of_this_machine=os.cpu_count(),
               cores_used_by_main_thread_server_printing_programs_and_job={'raised': cores[True], 'not raised': cores[False]})
    return found


def judge_job(check, found):
    check.must_be_awake()
    kept, build = check.output / 'job-turns.jsonl', hashlib.sha256(check.options.server.read_bytes()).hexdigest()
    if not check.options.plant:
        with kept.open('a') as file:
            file.write(json.dumps({'run': check.run, 'server': build, 'printing': check.options.printing,
                                   'never_flip': check.options.never_flip, 'turns': found}) + '\n')
        found = [turn for line in kept.read_text().splitlines() for entry in [json.loads(line)]
                 if (entry['server'], entry['printing'], entry.get('never_flip', False)) ==
                 (build, check.options.printing, check.options.never_flip) for turn in entry['turns']]
    if len(found) < 5:
        return check.claim(False, f'the CPU job was compared {len(found)} times, too few to tell')
    mean, least, most = loss(found)
    return check.claim(most <= LOSS, f'the CPU job loses {mean:.1%} by the raise, 95% between {least:.1%} and {most:.1%} '
                                     f'in {len(found)} turns (limit {LOSS:.0%})')


def body(check):
    check.room_for(check.options.seconds + check.options.job_turns * 4 * (SLICE_S + SETTLE_S))
    with Server(check, [{'name': 'printing', 'args': ['TOOL', 'flood', 'BOARD'], 'count': check.options.printing, 'tab': True},
                        {'name': 'cat', 'args': ['/bin/cat'], 'count': 2, 'tab': True},
                        {'name': 'work', 'args': ['TOOL', 'work', 'BOARD', WORK_SLOT, WORK_THREADS], 'tab': True}],
                slow_ms=20) as server:
        with check.printing(server, check.options.seconds):
            client = type_keys(check, server, check.options.seconds)
        if client:
            check.claim_client(client)
        check.claim_jobs(server)
        if server.process.poll() is None and check.options.job_turns:
            time.sleep(3)
            judge_job(check, compare_job(check, server, check.options.job_turns))
        check.claim_panes(server)


def more(parser):
    parser.add_argument('--job-turns', type=int, default=24, help='turns of four slices for the CPU job; 0 leaves it out')
    parser.add_argument('--one-client', action='store_true',
                        help='only the client that types asks for updates, as when one window is open; else a second one does')
    parser.add_argument('--never-flip', action='store_true',
                        help='leave the raise on in every slice; the loss that is then reported is the error of the method')
    parser.add_argument('--printing', type=int, default=10, help='panes that print without a pause')


if __name__ == '__main__':
    check = Check(__doc__, ['job-loses'], 20, more)
    check.main(body)
