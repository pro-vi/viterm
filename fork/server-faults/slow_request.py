#!/usr/bin/env python3
"""Where the time of a slow request goes: ten panes print without a pause while one client asks for one pane after the
other, and every request is followed from the client into the server and back. It decides that none takes over a second."""

import bisect
import statistics

from faultlib import Check, Client, Server


def follow(server, client):
    """Each request's time in three parts, and what the server's main thread did in the first two: until the server read the
    request, until it wrote the reply, and until the client had it."""
    events, mine = server.events(), {serial for serial, _, _ in client.requests}
    # The reply (codec: GetPaneRenderableDimensionsResponse) carries its request's serial.
    replies = {serial: at for at, kind, fd, serial, what, _ in events if kind == 'frame' and what == 52 and serial in mine}
    sockets = {fd for at, kind, fd, serial, what, _ in events if kind == 'frame' and what == 52 and serial in mine}
    reads = [at for at, kind, fd, *_ in events if kind == 'read' and fd in sockets]
    updates = [(at, unread) for at, kind, fd, serial, what, unread in events
               if kind == 'frame' and fd in sockets and serial == 0]
    held_up = [at for at, kind, fd, *_ in events if kind == 'held up' and fd in sockets]
    jobs = [(at, us, lock, cpu) for at, kind, _, us, lock, cpu in events if kind == 'job']
    update_times, job_times = [u[0] for u in updates], [j[0] for j in jobs]

    def between(name, start, end):
        written = updates[bisect.bisect_left(update_times, start):bisect.bisect_left(update_times, end)]
        ran = jobs[bisect.bisect_left(job_times, start):bisect.bisect_left(job_times, end)]
        return {f'{name}_ms': (end - start) / 1000, f'{name}_updates_written_to_it': len(written),
                f'{name}_jobs': len(ran), f'{name}_jobs_ms': sum(j[1] for j in ran) / 1000,
                f'{name}_lock_waits_ms': sum(j[2] for j in ran) / 1000, f'{name}_cpu_ms': sum(j[3] for j in ran) / 1000,
                f'{name}_longest_job_ms': max((j[1] for j in ran), default=0) / 1000,
                **({'updates_written_past_it': sum(unread > 0 for _, unread in written)} if name == 'unread' else {})}
    rows = []
    for serial, sent, got in client.requests:
        place = bisect.bisect_left(reads, sent)
        read = reads[place] if place < len(reads) else None
        wrote = replies.get(serial)
        until = read or sent + int(client.give_up * 1e6)
        row = {'serial': serial, 'sent': sent, 'ms': (got - sent) / 1000 if got else None, **between('unread', sent, until),
               'to_client_ms': (got - wrote) / 1000 if wrote and got else None,
               'client_kept_waiting_ms': client.own_wait(sent, got or until) / 1000,
               'socket_full': bisect.bisect_left(held_up, wrote or until) - bisect.bisect_left(held_up, sent)}
        if read and wrote:
            row.update(between('answering', read, wrote))
        rows.append(row)
    return rows


def body(check):
    o = check.options
    printing = {'name': 'printing', 'args': ['TOOL', 'flood', 'BOARD'], 'count': o.printing, 'tab': True}
    with Server(check, [printing, {'name': 'cat', 'args': ['/bin/cat'], 'tab': True}], events=True,
                slow_ms=20) as server:
        with check.printing(server, o.seconds):
            others = [Client(server, o.seconds, server.running('printing'), gap_ms=20) for _ in range(o.others)]
            client = Client(server, o.seconds, list(server.before), subscribe=o.subscribe).result()
            for other in others:
                other.result()
        rows = follow(server, client)
        times = sorted(row['ms'] if row['ms'] is not None else client.give_up * 1000 for row in rows)
        check.note(
            requests=len(rows), mean_ms=round(statistics.fmean(times), 2), p50_ms=times[len(times) // 2],
            p95_ms=times[len(times) * 95 // 100], p99_ms=times[len(times) * 99 // 100], longest_ms=times[-1],
            over_20_ms=sum(t > 20 for t in times), over_1000_ms=sum(t > 1000 for t in times),
            main_thread_jobs=server.trace.jobs, longest_job_ms=server.trace.longest_us / 1000,
            main_thread_busy_s=round(server.trace.busy_us / 1e6, 1), of_it_waiting_for_locks_s=round(server.trace.lock_us / 1e6, 1))
        slow = sorted((row for row in rows if row['ms'] is None or row['ms'] > 20),
                      key=lambda row: -(row['ms'] or 1e9))
        parts = {name: round(sum(row.get(name) or 0 for row in slow)) for name in (
            'unread_ms', 'answering_ms', 'to_client_ms', 'client_kept_waiting_ms')}
        check.note(slow_requests_together=dict(parts, all_ms=round(sum(row['ms'] or 0 for row in slow))))
        for row in slow[:o.show]:
            check.say('   ', ', '.join(f'{name.replace("_", " ")} {value:.1f}' if isinstance(value, float)
                                       else f'{name.replace("_", " ")} {value}' for name, value in row.items()
                                       if name not in ('serial', 'sent')))
        check.record['rows'] = rows
        check.claim_client(client)
        check.claim_jobs(server)
        check.claim_panes(server)


def more(parser):
    parser.add_argument('--printing', type=int, default=10, help='panes that print without a pause')
    parser.add_argument('--others', type=int, default=0, help='more clients that ask for the same updates')
    parser.add_argument('--subscribe', action='store_true', help='ask for updates first, as a window does')
    parser.add_argument('--show', type=int, default=12)


if __name__ == '__main__':
    check = Check(__doc__, [], 55, more)
    check.main(body)
