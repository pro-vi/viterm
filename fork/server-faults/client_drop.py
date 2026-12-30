#!/usr/bin/env python3
"""Clients go away in the middle of an update. A client asks for the updates of panes that print, reads until it holds a
part of a frame, stops reading until the server has filled the socket, and closes; others are killed while they read. The
server must let each of them go: no file stays open for it, and another client goes on being served."""

import contextlib
import subprocess
import time

from faultlib import Check, Client, Server

PRINTING, LEAVE, KILLED = 3, 15, 10


def body(check):
    plant, seconds = check.options.plant, check.options.seconds
    with Server(check, [{'name': 'printing', 'args': ['TOOL', 'flood', 'BOARD'], 'count': PRINTING},
                        {'name': 'cat', 'args': ['/bin/cat'], 'count': 3}]) as server:
        before = server.files().get('unix', 0)
        printing = server.running('printing')
        left, others = [], []
        with check.printing(server, seconds):
            client = Client(server, seconds, server.running('cat')[1:])
            leaving = subprocess.Popen([str(server.tool), 'leave', str(server.socket), str(LEAVE), str(printing[0])],
                                       stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, text=True)
            killed = 0
            for _ in range(KILLED):
                other = Client(server, 60, printing, gap_ms=0)
                time.sleep(0.3)
                other.process.kill()
                killed += other.process.wait() == -9
            with contextlib.suppress(subprocess.TimeoutExpired):
                leaving.wait(max(1, client.ends - time.monotonic()))
            leaving.kill()
            for line in leaving.communicate()[0].splitlines():
                words = line.split()
                if words[0] == 'left' and int(words[2]) < int(words[3]):
                    left.append(line)
            if plant == 'client-stays':
                others.append(Client(server, 60, printing))
            check.common_damage(server, server.running('cat')[0])
            client.result()
        check.claim(len(left) == LEAVE and killed == KILLED,
                    f'{len(left)} of {LEAVE} clients left inside an update, {killed} of {KILLED} were killed')
        after, deadline = before + 1, time.monotonic() + 10
        while server.process.poll() is None and after > before and time.monotonic() < deadline:
            after = server.files().get('unix', 0)
            time.sleep(0.2)
        check.claim(after <= before, f'the server let them go: {after} open sockets, {before} before they came')
        for other in others:
            other.process.kill()
            other.process.wait()
        check.claim_panes(server)
        check.claim_client(client)
        check.claim_jobs(server)


if __name__ == '__main__':
    check = Check(__doc__, ['client-stays'], 15)
    check.main(body)
