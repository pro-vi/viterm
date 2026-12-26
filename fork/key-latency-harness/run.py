"""Time keys through disposable mux servers while the CPU is short, one build against another. See README.md."""

import argparse
import contextlib
import hashlib
import importlib.util
import json
import math
import mmap
import os
from pathlib import Path
import platform
import plistlib
import random
import re
import shutil
import signal
import socket
import statistics
import subprocess
import sys
import tempfile
import threading
import time

HERE = Path(__file__).resolve().parent
OVER_MS = (30, 100, 250)
GAVE_UP = 20_000.0  # ms, the client's --give-up
IN_VM = os.environ.get('CHECKS_VM') == '1'
# What the bench may take of the Mac it runs on: minutes in any hour, and the load above which it does not start or stops.
MINUTES_AN_HOUR, NO_START_ABOVE, STOP_ABOVE = 12, 300, 350
SPENT = HERE.parents[1] / 'target/key-latency-spent.jsonl'
# Terminals left free for everyone else: a Mac has 511 (kern.tty.ptmx_max), and a pane that finds none cannot start.
SPARE_TERMINALS = 60
LIST_PANES, LIST_PANES_RESPONSE = 3, 4
# The same work, run at priority 47, takes this many times its fastest pass or more when a host withholds the CPU.
WITHHELD = 3

spec = importlib.util.spec_from_file_location('key_client', HERE / 'client.py')
key_client = importlib.util.module_from_spec(spec)
spec.loader.exec_module(key_client)


class TooBusy(Exception):
    """The Mac is too busy for the bench to go on."""


class Unusable(Exception):
    """A slice ran to its end, and its times do not show what they should."""


def output_of(*command, **options):
    return subprocess.run([str(part) for part in command], check=True, capture_output=True, text=True, **options).stdout


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def parse_build(value):
    name, _, rest = value.partition('=')
    directory, _, setting = rest.partition(':')
    settings = setting.split(',') if setting else []
    lists = [entry.partition('=')[2] for entry in settings if re.fullmatch(r'lists=\d+', entry)]
    priority = [entry for entry in settings if entry in ('raised', 'background')]
    if not name or not directory or len(lists) > 1 or len(priority) > 1 or len(lists + priority) < len(settings):
        raise argparse.ArgumentTypeError('expected NAME=DIR, or NAME=DIR:SETTING with raised or background, lists=N, '
                                         'or both with a comma between them')
    return {'name': name, 'from': Path(directory).resolve(), 'setting': setting,
            'priority': ''.join(priority), 'lists': int(lists[0]) if lists else None}


def seconds(clock):
    total = 0.0
    for part in clock.split(':'):
        total = total * 60 + float(part)
    return total


def threads_of(pid):
    """Each thread of a process as ps -M shows it, the main thread first: priority and CPU seconds."""
    rows = []
    for line in output_of('ps', '-M', '-p', pid).splitlines()[1:]:
        found = re.search(r'\s([A-Z?])\s+(\d+)[A-Z?]\s+(\d[\d:.]*)\s+(\d[\d:.]*)', line)
        if not found:
            raise RuntimeError('ps -M printed a row this does not read: ' + line)
        if found[1] != '?':  # a thread that ended while ps read it
            rows.append((int(found[2]), seconds(found[3]) + seconds(found[4])))
    return rows


def alive(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


def load():
    return round(os.getloadavg()[0], 1)


@contextlib.contextmanager
def running(*command, **options):
    process = subprocess.Popen([str(part) for part in command], **options)
    try:
        yield process
    finally:
        if process.poll() is None:
            process.send_signal(signal.SIGTERM)
        try:
            process.wait(30)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(30)


def room_for_panes():
    """How many panes can start now with enough terminals left for everyone else."""
    used = sum(bool(re.fullmatch(r'ttys\d{3}', name)) for name in os.listdir('/dev'))
    return int(output_of('sysctl', '-n', 'kern.tty.ptmx_max')) - used - SPARE_TERMINALS


class Server:
    """A server from one folder of binaries, with its panes and its typing client, in a folder of its own."""

    def __init__(self, binaries, realm, helper, options, log):
        self.helper, self.priority = helper, ''
        if options.panes > room_for_panes():
            raise RuntimeError(f'{options.panes} more panes would leave fewer than {SPARE_TERMINALS} terminals free')
        with contextlib.ExitStack() as stack:
            self.home = Path(tempfile.mkdtemp(prefix='home.', dir=realm))
            self.socket = str(self.home / 'sock')
            self.printing = printing = options.panes - options.idle - 1
            with (self.home / 'board').open('wb') as board:
                board.write(bytes(8 * options.panes))
            with (self.home / 'board').open('r+b') as board:
                self.board = memoryview(mmap.mmap(board.fileno(), 0)).cast('q')
            # Nothing else of the caller's environment: a server that fails to start a pane logs all of it.
            environment = {
                **{name: os.environ[name] for name in ('PATH', 'USER', 'LANG', 'TMPDIR') if name in os.environ},
                'HOME': str(self.home), 'WEZTERM_UNIX_SOCKET': self.socket, 'KEY_LATENCY_SOCKET': self.socket,
                'KEY_LATENCY_HELPER': str(helper), 'KEY_LATENCY_PRINTING': str(printing),
                'KEY_LATENCY_IDLE': str(options.idle), 'KEY_LATENCY_BOARD': str(self.home / 'board'),
                'KEY_LATENCY_PERIOD_MS': str(printing * 1000 / options.updates)}
            self.process = subprocess.Popen(
                [str(binaries['server']), '--config-file', str(HERE / 'bench.lua')],
                env=environment, stdout=log, stderr=subprocess.STDOUT)
            self.programs = {}
            stack.callback(self.end)
            stack.enter_context(running(helper, 'guard', self.process.pid))
            self.give('raised')  # only so that the panes are there sooner
            self.wait_for_panes(environment, binaries['cli'], options.panes)
            listed = [line.split(None, 2) for line in output_of('ps', '-axo', 'pid=,ppid=,comm=').splitlines()]
            self.programs = {int(pid): command.strip() for pid, parent, command in listed
                             if parent == str(self.process.pid)}
            if len(self.programs) != options.panes:
                raise RuntimeError(f'the server has {len(self.programs)} programs for {options.panes} panes')
            self.wait_until_quiet()
            self.hold()
            self.give('')
            self.client = stack.enter_context(running(
                sys.executable, HERE / 'client.py', '--socket', self.socket, '--pane', self.typing_pane,
                '--panes', self.home / 'panes.json', '--give-up', GAVE_UP / 1000,
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True))
            stack.callback(lambda: self.client.stdin.close())
            self.stack = stack.pop_all()

    def give(self, priority):
        """Give the running server a build's priority, from outside, and take back the one before."""
        if priority == self.priority:
            return
        pid = self.process.pid
        if 'background' in (priority, self.priority):
            # Every thread of the server goes to priority 4 and back. nice would do nothing: on macOS 26.7.1 it leaves
            # a thread at 31 unless the thread set a priority of its own.
            output_of('taskpolicy', '-b' if priority == 'background' else '-B', '-p', pid)
        # Role 2, an application's, takes the main thread alone from priority 31 to 46 (macOS 26.7.1); 0 takes it back.
        if key_client.SYSTEM.setpriority(key_client.PRIO_DARWIN_ROLE, pid, 2 if priority == 'raised' else 0):
            raise RuntimeError('the server did not take the role')
        self.priority = priority

    def wait_for_panes(self, environment, cli, count):
        command = [str(cli), '--skip-config', 'cli', '--prefer-mux', '--no-auto-start', 'list',
                   '--format', 'json']
        deadline = time.monotonic() + 180
        while time.monotonic() < deadline:
            if self.process.poll() is not None:
                raise RuntimeError('the server ended while starting; see server.log')
            if Path(self.socket).exists():
                listed = subprocess.run(command, env=environment, capture_output=True, text=True)
                panes = json.loads(listed.stdout) if listed.returncode == 0 else []
                if len(panes) == count:
                    (self.home / 'panes.json').write_text(listed.stdout)
                    self.typing_pane = min(entry['pane_id'] for entry in panes)
                    if [e['size']['cols'] for e in panes if e['pane_id'] == self.typing_pane] != [1000]:
                        raise RuntimeError('the first pane is not the one that runs cat')
                    return
            time.sleep(0.5)
        raise RuntimeError(f'the server did not reach {count} panes')

    def wait_until_quiet(self):
        """The panes' first rows are parsed once the server uses little CPU."""
        def used():
            return time.monotonic(), sum(thread[1] for thread in threads_of(self.process.pid))
        deadline, before = time.monotonic() + 90, used()
        while time.monotonic() < deadline:
            time.sleep(1)
            now = used()
            if (now[1] - before[1]) / (now[0] - before[0]) < 0.3:
                return
            before = now
        raise RuntimeError('the server did not become quiet after its panes started')

    def hold(self, on=True):
        """Stop the panes' redraws, or let them go on, so that only the server being timed has work."""
        self.board[0] = on
        for pid, command in self.programs.items():
            if command == str(self.helper):
                os.kill(pid, signal.SIGUSR1)

    def redraws(self):
        """How many redraws the panes' programs have made, as they count them."""
        return sum(self.board[1:])

    def end(self):
        self.process.terminate()
        try:
            self.process.wait(20)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait(20)
        # The programs lose their terminal with the server; one that stays is ended by its pid.
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline and any(map(alive, self.programs)):
            time.sleep(0.2)
        for pid in filter(alive, self.programs):
            with contextlib.suppress(ProcessLookupError):
                os.kill(pid, signal.SIGKILL)

    def close(self):
        self.stack.close()


class Lister(threading.Thread):
    """Asks for the pane list at a steady rate, however long each answer takes, as `wezterm cli list` does it: a new
    connection, the one request, and an end once the answer is read."""

    def __init__(self, server, rate):
        super().__init__(daemon=True)
        self.server, self.rate = server, rate
        self.done = threading.Event()
        self.took, self.failed, self.asking, self.size = [], 0, [], None

    def run(self):
        begin, ticks = time.monotonic(), 0
        while self.rate and not self.done.wait(max(0, begin + ticks / self.rate - time.monotonic())):
            ticks += 1
            self.asking.append(threading.Thread(target=self.ask, daemon=True))
            self.asking[-1].start()

    def ask(self):
        begun = time.monotonic()
        try:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as peer:
                peer.settimeout(30)
                peer.connect(self.server.socket)
                peer.sendall(key_client.mux_push.frame(LIST_PANES, b'', 1))
                data, length, body = b'', None, 0
                while length is None or len(data) < body + length:
                    more = peer.recv(1 << 18)
                    if not more:
                        raise OSError('the server closed the connection')
                    data += more
                    with contextlib.suppress(IndexError):
                        length, body = key_client.number(data, 0)
                        length &= ~key_client.COMPRESSED
                _, at = key_client.number(data, body)
                if key_client.number(data, at)[0] != LIST_PANES_RESPONSE:
                    raise OSError('the answer is not a pane list')
            self.took.append(time.monotonic() - begun)
            self.size = len(data)
        except OSError:
            self.failed += 1

    def stop(self):
        self.done.set()
        self.join()
        for thread in self.asking:
            thread.join(30)


def read_line(process, deadline):
    """The client's next line, or an end to the slice when it stops, takes too long or the Mac gets too busy."""
    lines = []
    reader = threading.Thread(target=lambda: lines.append(process.stdout.readline()), daemon=True)
    reader.start()
    while reader.is_alive():
        reader.join(1)
        if not IN_VM and load() > STOP_ABOVE:
            raise TooBusy(f'load {load()} is above {STOP_ABOVE}')
        if time.monotonic() > deadline:
            raise RuntimeError('the slice took too long')
    if not lines or not lines[0]:
        raise RuntimeError('the client ended')
    return lines[0]


def measure(server, build, loaded, helper, options):
    """One slice: the server's panes, the pane lists and the typing client together, with whatever watches them."""
    background = build['priority'] == 'background'
    server.give('' if background else build['priority'])
    with contextlib.ExitStack() as stack:
        loads = [load()]
        if loaded:
            stack.enter_context(running(helper, 'load', *options.workers))
        server.hold(False)
        stack.callback(server.hold)
        lister = Lister(server, options.lists if build['lists'] is None else build['lists'])
        lister.start()
        stack.callback(lister.stop)
        deadline = time.monotonic() + 60
        server.client.stdin.write(json.dumps({'settle': options.settle, 'seconds': options.seconds,
                                              'rate': options.keys, 'resize_every': options.resize_every}) + '\n')
        server.client.stdin.flush()
        if read_line(server.client, deadline) != 'started\n':
            raise RuntimeError('the client did not start typing')
        if background:
            # Only now: on a busy Mac a background server may answer nothing at all, not even to say that it is ready.
            server.give('background')
            stack.callback(server.give, '')
        waiting = stack.enter_context(running(helper, 'wait', stdout=subprocess.PIPE, text=True))
        watcher = stack.enter_context(running(helper, 'watch', server.process.pid, stdout=subprocess.PIPE, text=True))
        first = time.monotonic(), threads_of(server.process.pid)
        redrawn = time.monotonic(), server.redraws()
        client_priorities = [thread[0] for thread in threads_of(server.client.pid)]
        loads.append(load())
        if read_line(server.client, deadline) != 'typed\n':
            raise RuntimeError('the client did not finish typing')
        redrawn = (server.redraws() - redrawn[1]) / (time.monotonic() - redrawn[0])
        for watching in (watcher, waiting):
            watching.send_signal(signal.SIGTERM)
        last = time.monotonic(), threads_of(server.process.pid)
        main_thread, late = json.loads(watcher.stdout.readline()), json.loads(waiting.stdout.readline())
        record = json.loads(read_line(server.client, deadline))
        loads.append(load())
    if min(client_priorities) < 46:
        raise Unusable(f'the client itself waits for a CPU: its threads read {client_priorities}')
    if redrawn < 0.8 * options.updates:
        raise Unusable(f'the panes redrew {redrawn:.0f} times a second, not {options.updates:.0f}')
    if IN_VM and late['work_mean'] > WITHHELD * late['work_fastest']:
        raise Unusable(f'the host withheld the CPU from this VM: the same work took '
                       f'{late["work_mean"] / late["work_fastest"]:.0f} times its fastest pass')
    elapsed = last[0] - first[0]
    record.update(
        loads=loads, redraws_per_s=round(redrawn, 1), main_thread=main_thread,
        client_priorities=client_priorities, late_wake_ms=late,
        main_thread_cpu_ps=round((last[1][0][1] - first[1][0][1]) / elapsed, 4), main_priority_ps=last[1][0][0],
        server_cpu=round((sum(t[1] for t in last[1]) - sum(t[1] for t in first[1])) / elapsed, 4),
        server_threads=len(last[1]),
        other_priorities={str(p): sum(t[0] == p for t in last[1][1:]) for p in sorted({t[0] for t in last[1][1:]})},
        lists={'answered': len(lister.took), 'failed': lister.failed, 'bytes': lister.size,
               'mean_ms': round(statistics.fmean(lister.took) * 1000, 1) if lister.took else None})
    return record


def percentile(values, share):
    ordered = sorted(values)
    return ordered[max(0, math.ceil(share * len(ordered)) - 1)]


def times(record, which):
    # A key that had not come back when the client gave up counts as that long.
    return [GAVE_UP if key[which] is None else key[which] for key in record['keys']]


def figures(values):
    return dict(n=len(values), missing=values.count(GAVE_UP), mean=statistics.fmean(values),
                p50=percentile(values, .5), p95=percentile(values, .95), p99=percentile(values, .99),
                **{f'over{limit}': sum(value > limit for value in values) for limit in OVER_MS})


def ratio(one, other, draws=4000):
    """Two builds' times from the same rounds, the second against the first: the average of the ratios, how far single
    rounds spread, and the range that holds the average in 95% of resamplings."""
    logs = [math.log(b / a) for a, b in zip(one, other)]
    chance = random.Random(1)
    means = sorted(statistics.fmean(chance.choices(logs, k=len(logs))) for _ in range(draws))
    return {'average': math.exp(statistics.fmean(logs)), 'low': math.exp(means[int(draws * .025)]),
            'high': math.exp(means[int(draws * .975)]), 'least': math.exp(min(logs)), 'most': math.exp(max(logs)),
            'slower_in': sum(value > 0 for value in logs), 'rounds': len(logs)}


def report(records, baseline):
    names = list(dict.fromkeys(record['build'] for record in records))
    if baseline:
        names.sort(key=lambda name: name != baseline)
    conditions = list(dict.fromkeys(record['condition'] for record in records))
    lines = []

    def slices(name, condition):
        return [record for record in records if record['build'] == name and record['condition'] == condition]
    pairs = [(name, condition) for condition in conditions for name in names if slices(name, condition)]

    for which, title in (('echo_ms', 'until the typed character is shown'), ('reply_ms', 'until the reply')):
        lines.append(f'{title}, ms, all slices together')
        lines.append(f'{"build":<16}{"condition":<8}{"keys":>6}{"p50":>8}{"p95":>8}{"p99":>8}{"mean":>8}'
                     f'{">30":>6}{">100":>6}{">250":>6}{"none":>6}')
        for name, condition in pairs:
            f = figures([value for record in slices(name, condition) for value in times(record, which)])
            lines.append(f'{name:<16}{condition:<8}{f["n"]:>6}{f["p50"]:>8.1f}{f["p95"]:>8.1f}{f["p99"]:>8.1f}'
                         f'{f["mean"]:>8.1f}{f["over30"]:>6}{f["over100"]:>6}{f["over250"]:>6}{f["missing"]:>6}')
        lines.append('')
    lines.append('each slice in turn, mean ms until the typed character is shown')
    for name, condition in pairs:
        lines.append(f'{name:<16}{condition:<8}' + ' '.join(
            f'{figures(times(record, "echo_ms"))["mean"]:6.1f}' for record in slices(name, condition)))
    lines.append('')
    lines.append(f'{"middle slice":<16}{"":<8}{"load":>6}{"main cpu":>9}{"main wants":>11}{"server":>8}{"threads":>8}'
                 f'{"main pri":>9}{"redraws/s":>10}{"updates/s":>10}{"wake@47":>8}{"wake@31":>8}{"list ms":>8}')
    for name, condition in pairs:
        def middle(pick):
            return statistics.median(pick(record) for record in slices(name, condition))
        priorities = {}
        for record in slices(name, condition):
            for priority, count in record['main_thread']['priorities'].items():
                priorities[int(priority)] = priorities.get(int(priority), 0) + count
        lines.append(
            f'{name:<16}{condition:<8}{middle(lambda r: r["loads"][1]):>6.0f}'
            f'{middle(lambda r: r["main_thread"]["cpu"]):>9.1%}'
            f'{middle(lambda r: r["main_thread"]["wants_or_has_cpu"]):>11.0%}'
            f'{middle(lambda r: r["server_cpu"]):>8.1%}{middle(lambda r: r["server_threads"]):>8.0f}'
            f'{max(priorities, key=priorities.get):>9}{middle(lambda r: r["redraws_per_s"]):>10.0f}'
            f'{middle(lambda r: r["updates_per_s"]):>10.0f}'
            f'{middle(lambda r: r["late_wake_ms"]["raised"]["mean"]):>8.2f}'
            f'{middle(lambda r: r["late_wake_ms"]["ordinary"]["mean"]):>8.2f}'
            f'{middle(lambda r: r["lists"]["mean_ms"] or math.inf):>8.0f}')
    lines += ['', 'slices of the same round against each other, until the typed character is shown']
    what = {record['build']: record['what'] for record in records}
    for condition in conditions:
        for place, name in enumerate(names):
            # Against the same build under another name, which shows what the bench cannot tell apart, and the baseline.
            twin = next((other for other in names[:place] if what[other] == what[name]), None)
            for other in dict.fromkeys(filter(None, (twin, names[0] if place else None))):
                one, two = ({r['round']: figures(times(r, 'echo_ms')) for r in slices(n, condition)}
                            for n in (other, name))
                both = sorted(one.keys() & two.keys())
                if len(both) < 2:
                    continue
                lines.append(f'{condition} {name} / {other}{" (the same build)" if other == twin else ""}')
                for figure in ('mean', 'p95'):
                    f = ratio([one[number][figure] for number in both], [two[number][figure] for number in both])
                    lines.append(
                        f'  {figure:<5}{f["average"]:6.2f}x, 95% between {f["low"]:.2f}x and {f["high"]:.2f}x; single '
                        f'rounds {f["least"]:.2f}x to {f["most"]:.2f}x, slower in {f["slower_in"]} of {f["rounds"]}')
    return '\n'.join(lines)


def spent_in_the_last_hour():
    if not SPENT.exists():
        return 0
    now = time.time()
    entries = [json.loads(line) for line in SPENT.read_text().splitlines()]
    return sum(max(0, entry['until'] - max(entry['from'], now - 3600)) for entry in entries) / 60


@contextlib.contextmanager
def spending():
    begun = time.monotonic()
    try:
        yield
    finally:
        begun = time.time() - (time.monotonic() - begun)  # leaves out the time the Mac slept
        SPENT.parent.mkdir(exist_ok=True)
        with SPENT.open('a') as writer:
            writer.write(json.dumps({'from': begun, 'until': time.time()}) + '\n')


def in_turn(turns, number):
    """The order of one round. Each round is followed by its mirror image, so after two rounds no build has been earlier
    than another on average. After as many rounds as there are builds, or twice that when their number is odd, each has
    had each place equally often and has followed each other one equally often (a Williams design)."""
    count = len(turns)
    first = [(step + 1) // 2 if step % 2 else -(step // 2) for step in range(count)]
    row = number // 2 % (count if count % 2 else count // 2)
    order = [turns[(place + row) % count] for place in first]
    return order[::-1] if number % 2 else order


def session(options, runs_file):
    """Every build's server at once, one of them with work at a time, in slices that take turns until time is up."""
    begun = time.monotonic()
    existing = [json.loads(line) for line in runs_file.read_text().splitlines()] if runs_file.exists() else []
    number = 1 + max((record['round'] for record in existing), default=-1)
    unusable = 0
    with contextlib.ExitStack() as stack:
        realm = Path(tempfile.mkdtemp(prefix='vkl.', dir='/private/tmp'))
        stack.callback(shutil.rmtree, realm, ignore_errors=True)
        helper = realm / 'helper'
        output_of('cc', '-O2', '-o', helper, HERE / 'helper.c')
        # Builds from the same folder share one server and differ in the setting it is given.
        folders = {}
        for folder in dict.fromkeys(build['from'] for build in options.build):
            # Run from a new path: a changed file on the checks VM's shared folder can keep running in its old form.
            place = realm / f'binaries{len(folders)}'
            place.mkdir()
            folders[folder] = {name: Path(shutil.copy2(folder / file, place / file))
                               for name, file in (('server', 'wezterm-mux-server'), ('cli', 'wezterm'))}
            folders[folder]['sha256'] = digest(folders[folder]['server'])
        options.panes = options.panes or min(210, room_for_panes() // len(folders))
        with (options.output / 'sessions.jsonl').open('a') as sessions:
            sessions.write(json.dumps({
                'at': time.strftime('%Y-%m-%d %H:%M:%S %Z'), 'first_round': number, 'cores': os.cpu_count(),
                'macos': platform.mac_ver()[0], 'scheduler': output_of('sysctl', '-n', 'kern.sched').strip(),
                'in_vm': IN_VM, 'load': os.getloadavg(),
                'options': {key: value for key, value in vars(options).items() if key not in ('build', 'output')},
                'builds': [{'name': b['name'], 'setting': b['setting'], 'from': str(b['from']),
                            'version': output_of(folders[b['from']]['server'], '--version').strip(),
                            'server_sha256': folders[b['from']]['sha256'],
                            'cli_sha256': digest(folders[b['from']]['cli'])}
                           for b in options.build]}) + '\n')
        log = stack.enter_context((options.output / 'server.log').open('a'))
        out = stack.enter_context(runs_file.open('a'))
        servers = {}
        for folder, binaries in folders.items():
            servers[folder] = Server(binaries, realm, helper, options, log)
            stack.callback(servers[folder].close)
        print(f'{options.panes} panes in each of {len(servers)} servers, ready after {time.monotonic() - begun:.0f} s',
              flush=True)
        turns = [(build, condition) for build in options.build for condition in options.conditions]
        longest_round = 0
        for number in range(number, number + options.rounds):
            order = in_turn(turns, number)
            round_begun = time.monotonic()
            if round_begun - begun + longest_round > options.minutes * 60:
                print('time is up', flush=True)
                break
            for build, condition in order:
                since = time.monotonic()
                try:
                    if not IN_VM and load() > NO_START_ABOVE:
                        raise TooBusy(f'load {load()} is above {NO_START_ABOVE}')
                    record = measure(servers[build['from']], build, condition == 'loaded', helper, options)
                except TooBusy as reason:
                    print(f'round {number}: stopped, {reason}', flush=True)
                    return unusable
                except Unusable as reason:
                    unusable += 1
                    print(f'round {number} {build["name"]} {condition}: no result, {reason}', flush=True)
                    continue
                record.update(
                    build=build['name'], what=f'{folders[build["from"]]["sha256"]}:{build["setting"]}', round=number,
                    condition=condition, panes=options.panes, at=time.strftime('%H:%M:%S'),
                    took_s=round(time.monotonic() - since, 1))
                out.write(json.dumps(record) + '\n')
                out.flush()
                echo = figures(times(record, 'echo_ms'))
                print(f'{record["at"]} round {number} {build["name"]} {condition}: mean {echo["mean"]:.1f} '
                      f'p95 {echo["p95"]:.1f} ms, main thread has {record["main_thread"]["cpu"]:.1%} and wants '
                      f'{record["main_thread"]["wants_or_has_cpu"]:.0%}, load {record["loads"][1]}', flush=True)
            longest_round = max(longest_round, time.monotonic() - round_begun)
    return unusable


def own_priority():
    return int(output_of('ps', '-o', 'pri=', '-p', os.getpid()))


def run_at_ordinary_priority():
    """Run this same command as a launchd job, pass its output on, and return its exit code.

    The agent that runs commands in the checks VM holds them at priority 20 (Tart guest agent, macOS 26.6.2), while a
    program started from a terminal has 31, and a process cannot lift a limit it was started under.
    """
    label = f'key-latency.{os.getpid()}'
    domain = f'gui/{os.getuid()}'
    with tempfile.TemporaryDirectory(prefix='vkl.', dir='/private/tmp') as folder:
        said, state, job = (Path(folder) / name for name in ('output', 'state', 'job.plist'))
        said.touch()
        job.write_bytes(plistlib.dumps({
            'Label': label, 'ProgramArguments': [sys.executable, str(Path(__file__).resolve()), *sys.argv[1:]],
            'WorkingDirectory': os.getcwd(), 'ProcessType': 'Interactive', 'RunAtLoad': True, 'ExitTimeOut': 60,
            'StandardOutPath': str(said), 'StandardErrorPath': str(said),
            'EnvironmentVariables': {
                **{name: os.environ[name] for name in ('PATH', 'HOME', 'USER', 'CHECKS_VM') if name in os.environ},
                'PYTHONDONTWRITEBYTECODE': '1', 'KEY_LATENCY_JOB': f'{os.getpid()} {state}'}}))
        output_of('launchctl', 'bootstrap', domain, job)
        try:
            with said.open() as reader:
                begun = time.monotonic()
                while True:
                    words = state.read_text().split() if state.exists() else []
                    gone = not alive(int(words[0])) if words else time.monotonic() - begun > 120
                    sys.stdout.write(reader.read())
                    sys.stdout.flush()
                    if len(words) > 1 or gone:
                        return int(words[1]) if len(words) > 1 else 1
                    time.sleep(1)
        finally:
            subprocess.run(['launchctl', 'bootout', f'{domain}/{label}'], capture_output=True)


def run_as_job(starter, state):
    """What the launchd job runs: main(), with its pid and then its exit code left where the starter looks. A starter
    that was killed cannot end the job, so the job ends itself when the starter is gone."""
    def watch():
        while alive(starter):
            time.sleep(1)
        os.kill(os.getpid(), signal.SIGTERM)
    state.write_text(f'{os.getpid()} ')
    threading.Thread(target=watch, daemon=True).start()
    code = 1
    try:
        main()
        code = 0
    except SystemExit as leaving:
        code = leaving.code if isinstance(leaving.code, int) else 1
        raise
    finally:
        sys.stdout.flush()
        with contextlib.suppress(FileNotFoundError), state.open('a') as writer:
            writer.write(str(code))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True, help='folder for runs.jsonl; more sessions append to it')
    parser.add_argument('--build', type=parse_build, action='append', default=[], metavar='NAME=DIR[:SETTING]',
                        help='a folder with wezterm-mux-server and wezterm, repeatable, the first one the baseline; '
                             'builds that name the same folder share one server; '
                             'SETTING is raised or background, a priority given to the running server from outside, '
                             'or lists=N, its own rate of pane list requests')
    parser.add_argument('--rounds', type=int, default=1000, help='stop after this many slices of each build')
    parser.add_argument('--minutes', type=float, default=11.5, help='stop before this much time is used')
    parser.add_argument('--seconds', type=float, default=8, help='typing time of one slice')
    parser.add_argument('--settle', type=float, default=2, help='time a server has work before its first key')
    parser.add_argument('--keys', type=float, default=10, help='keys a second')
    parser.add_argument('--panes', type=int,
                        help='in each server; 210, or fewer when several servers share the terminals')
    parser.add_argument('--idle', type=int, default=40, help='panes that print nothing after their first rows')
    parser.add_argument('--updates', type=float, default=85, help='pane updates a second, all panes together')
    parser.add_argument('--lists', type=float, default=5, help='pane list requests a second')
    parser.add_argument('--resize-every', type=float, default=0, help='seconds between resizes of every pane')
    parser.add_argument('--conditions', default='as-is', help='as-is, loaded or both; loaded only in the checks VM')
    parser.add_argument('--workers', default='0,80,0', help='CPU workers when loaded: spinning,bursting,spawning')
    parser.add_argument('--baseline', help='the build the others are set against, if not the first')
    parser.add_argument('--report-only', action='store_true')
    options = parser.parse_args()
    options.workers, options.conditions = options.workers.split(','), options.conditions.split(',')
    runs_file = options.output / 'runs.jsonl'
    if options.report_only:
        print(report([json.loads(line) for line in runs_file.read_text().splitlines()], options.baseline))
        return
    if not options.build or len({build['name'] for build in options.build}) != len(options.build):
        parser.error('name at least one --build, each with a name of its own')
    if options.settle + options.seconds > 30:
        parser.error('a slice is at most 30 s, so that with the wait for its last keys it stays under a minute')
    if not IN_VM:
        if 'loaded' in options.conditions:
            parser.error('a loaded slice fills every core: run it with checks-vm run')
        if spent_in_the_last_hour() + options.minutes > MINUTES_AN_HOUR:
            parser.error(f'{spent_in_the_last_hour():.1f} of the {MINUTES_AN_HOUR} minutes in an hour are used')
        if load() > NO_START_ABOVE:
            parser.error(f'load {load()} is above {NO_START_ABOVE}')
    # A stop from outside unwinds like an error, so that every process started here is ended.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    if own_priority() < 31 and IN_VM:
        sys.exit(run_at_ordinary_priority())
    options.output.mkdir(parents=True, exist_ok=True)
    with contextlib.nullcontext() if IN_VM else spending():
        unusable = session(options, runs_file)
    print()
    print(report([json.loads(line) for line in runs_file.read_text().splitlines()], options.baseline))
    if unusable:
        sys.exit(f'{unusable} slices gave no result')


if __name__ == '__main__':
    if 'KEY_LATENCY_JOB' in os.environ:
        starter, state = os.environ.pop('KEY_LATENCY_JOB').split()
        run_as_job(int(starter), Path(state))
    else:
        main()
