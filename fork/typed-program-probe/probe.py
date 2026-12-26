"""Time letters typed into a program through a disposable mux server, the program raised or not. See README.md."""

import argparse
import contextlib
import ctypes
import hashlib
import importlib.util
import itertools
import json
import math
import os
from pathlib import Path
import platform
import random
import re
import shlex
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import termios
import time

HERE = Path(__file__).resolve().parent
ALPHABET = 'qzxjvkw'  # letters that a program seldom shows next to each other by itself
LEAD = 4  # letters typed before the timed ones, so that every timed one is looked for behind a word no screen shows
LATE_MS = 100
GAVE_UP_MS = 10_000.0
LOW_LOAD = 70  # below this the CPU is not short, and a slice says little
BAR = 3  # how many times lower the median has to be
FEWEST_ROUNDS = 3
FEWEST_LATE = 5
CHANCE = 1 / 16
WORDS = {True: 'PASS', False: 'FAIL', None: 'CANNOT TELL'}
NO_ROLE, ON_SCREEN = 0, 2
# What each kind of slice asks of the server and which role the program then has. A client that has not sent its name
# (codec::SetClientId) is nobody to the server, so its letters do not count as typing.
CONDITIONS = {
    'on': {'option': True, 'named': True, 'role': ON_SCREEN},
    'server-only': {'option': True, 'named': False, 'role': NO_ROLE},
    'off': {'option': False, 'named': True, 'role': NO_ROLE},
    'by-hand': {'option': True, 'named': False, 'role': ON_SCREEN},
}
# No hooks, which would tell other programs of this session, and no messages from other sessions.
CLAUDE_SETTINGS = {'disableAllHooks': True, 'crossSessionInbound': 'refuse'}
BUILD = """set -e; cd "$(mktemp -d /private/tmp/vtp-build.XXXXXX)"; trap 'rm -rf "$PWD"' EXIT
for i in 1 2 3 4 5 6; do echo "int f$i(int x) { return x * $i; }" > f$i.c; done
printf 'all: f1.o f2.o f3.o f4.o f5.o f6.o\\n%%.o: %%.c\\n\\tcc -O2 -c $< -o $@ && sleep 1\\n' > Makefile
make -j2"""

libproc = ctypes.CDLL('/usr/lib/libproc.dylib', use_errno=True)


def load_harness(folder):
    """The key latency harness beside this probe: its client for the server's protocol, and its helper program."""
    global harness, key_client
    if not (folder / 'client.py').exists():
        sys.exit(f'{folder} holds no key latency harness; name its folder with --harness')
    spec = importlib.util.spec_from_file_location('key_latency', folder / 'run.py')
    harness = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(harness)
    key_client = harness.key_client


class CannotTell(Exception):
    """The run does not show whether the change helps."""


class NotRaised(Exception):
    """The server did not do what is to be measured."""


def role_of(pid):
    """The role macOS has for a process: 0 for none, 2 for an app on screen; None if the process is gone."""
    ctypes.set_errno(0)
    role = key_client.SYSTEM.getpriority(key_client.PRIO_DARWIN_ROLE, pid)
    return None if role < 0 else role


def set_role(pid, role):
    if key_client.SYSTEM.setpriority(key_client.PRIO_DARWIN_ROLE, pid, role):
        raise CannotTell(f'macOS did not take role {role} for the program: {os.strerror(ctypes.get_errno())}')


def children_of(pid):
    room = (ctypes.c_int * 4096)()
    count = libproc.proc_listchildpids(pid, room, ctypes.sizeof(room))
    return [child for child in room[:max(count, 0)] if child > 0]


def descendants_of(pid):
    found = []
    for child in children_of(pid):
        found += [child, *descendants_of(child)]
    return found


def name_of(pid):
    room = ctypes.create_string_buffer(256)
    libproc.proc_name(pid, room, len(room))
    return room.value.decode(errors='replace')


def until(done, limit, what):
    deadline = time.monotonic() + limit
    while time.monotonic() < deadline:
        result = done()
        if result:
            return result
        time.sleep(0.02)
    raise CannotTell(f'{what} within {limit} s')


def shows(payload, letters):
    # A row travels as one string, or as cells: a length, the character and its attributes each. The attributes are the
    # same for the whole word, so that nothing can stand between two of its letters.
    word = letters.encode()
    cells = b'\x01%c(.{4,24}?)' % word[0] + b''.join(b'\x01%c\\1' % letter for letter in word[1:])
    return word in payload or len(word) > 1 and re.search(cells, payload, re.S)


class Typing:
    """One word typed into the program: when each letter was sent, answered, and first seen on the program's screen."""

    def __init__(self, server, word):
        self.server, self.client, self.word = server, server.sender, word
        self.at = len(self.client.frames)
        self.sent, self.serials, self.replied, self.shown = [], [], {}, []

    def press(self, letter):
        assert letter in ALPHABET  # never a key that could submit what is typed
        self.serials.append(self.server.serial())
        self.sent.append(time.monotonic())
        self.client.send(key_client.SEND_KEY_DOWN, key_client.key(self.server.typed, letter), self.serials[-1])

    def read(self):
        client = self.client
        if client.errors:
            raise CannotTell('the client failed: ' + ', '.join(client.errors))
        for arrived, serial, kind, packed, payload in client.frames[self.at:]:
            self.at += 1
            if kind == key_client.ERROR_RESPONSE:
                raise CannotTell(f'the server answered request {serial} with an error')
            if kind == key_client.UNIT_RESPONSE:
                self.replied[serial] = arrived
            if kind != key_client.CHANGES:
                continue
            payload = self.server.decompress(payload) if packed else payload
            if key_client.number(payload, 0)[0] != self.server.typed:
                continue
            while len(self.shown) < len(self.word) and shows(payload, self.word[:len(self.shown) + 1]):
                self.shown.append(arrived)
        return len(self.shown)

    def times(self):
        """For each timed letter, milliseconds until the server's reply and until it was on the program's screen."""
        begun = self.sent[LEAD]
        if any(shown < sent for shown, sent in list(zip(self.shown, self.sent))[LEAD:]):
            raise RuntimeError('a letter was taken for shown before it was typed')
        return [{'at': round(sent - begun, 3),
                 'reply_ms': round((self.replied[serial] - sent) * 1000, 2) if serial in self.replied else None,
                 'shown_ms': round((self.shown[i] - sent) * 1000, 2) if i < len(self.shown) else None}
                for i, (sent, serial) in enumerate(zip(self.sent, self.serials)) if i >= LEAD]


class Server:
    """A disposable mux server with the program that is typed into and a second pane, and two clients: one with a name,
    as a window has, and one without. Both are always there and get every redraw; one of them types at a time."""

    def __init__(self, binary, program, realm, helper, log):
        self.realm, self.helper, self.by_hand = realm, helper, False
        self.serials = itertools.count(1)
        self.words = itertools.permutations(ALPHABET, LEAD)  # each word starts in its own way
        with contextlib.ExitStack() as stack:
            (realm / 'config').mkdir()
            shutil.copy(HERE / 'server.lua', realm / 'config')
            self.switch(True, wait=False)
            (realm / 'program.sh').write_text(
                f'echo $$ > {shlex.quote(str(realm / "pid"))}\n'
                'unset $(env | sed -n "s/^\\(WEZTERM_[A-Z_]*\\)=.*/\\1/p")\n' + program)
            # Nothing else of the caller's environment reaches the server or the programs in its panes.
            environment = {
                **{name: os.environ[name] for name in ('PATH', 'USER', 'LOGNAME', 'SHELL', 'LANG', 'TMPDIR')
                   if name in os.environ},
                'HOME': str(realm), 'TYPED_PROGRAM_HOME': str(realm), 'WEZTERM_UNIX_SOCKET': str(realm / 'sock')}
            self.process = subprocess.Popen(
                [str(binary), '--config-file', str(realm / 'config/server.lua')],
                env=environment, cwd=realm, stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT)
            stack.callback(self.end)
            stack.enter_context(harness.running(helper, 'guard', self.process.pid))
            self.typed, self.other = map(int, until(lambda: self.running() and self.text('panes'), 60,
                                                    'the server did not open its panes').split())
            self.pid = int(until(lambda: self.text('pid'), 60, 'the program did not start'))
            self.wait_for_switch(True)

            key_client.raise_process()
            key_client.raise_thread()
            self.decompress = key_client.decompressor()
            self.named, self.nameless = (key_client.KeyClient(str(realm / 'sock')) for _ in range(2))
            stack.callback(self.named.close)
            stack.callback(self.nameless.close)
            self.sender = self.nameless
            text, leb = key_client.text, key_client.leb
            identity = text('probe') + text('probe') + leb(os.getpid()) + leb(1) + leb(0) + b'\0'
            self.named.send(key_client.SET_CLIENT_ID, identity + b'\0', self.serial())
            for client in (self.named, self.nameless):
                client.send(key_client.GET_CHANGES, leb(self.typed), self.serial())
            until(lambda: self.named.frames and self.nameless.frames, 30, 'the server did not answer')
            until(lambda: min(thread[0] for thread in harness.threads_of(os.getpid())) >= 46, 10,
                  'the probe itself waits for a CPU: its threads did not reach priority 46')
            self.stack = stack.pop_all()

    def serial(self):
        return next(self.serials)

    def text(self, name):
        path = self.realm / name
        return path.read_text().strip() if path.exists() else ''

    def running(self):
        if self.process.poll() is not None:
            raise CannotTell('the server ended by itself; see server.log')
        return True

    def switch(self, on, wait=True):
        """Turn the server's option on or off, and wait until macOS shows that the server did it."""
        (self.realm / 'option.new').write_text('on' if on else 'off')
        os.rename(self.realm / 'option.new', self.realm / 'config/option')
        if wait:
            self.wait_for_switch(on)

    def wait_for_switch(self, on):
        until(lambda: self.running() and role_of(self.process.pid) == (ON_SCREEN if on else NO_ROLE), 30,
              f'the server did not turn its option {"on" if on else "off"}')

    def focus(self, pane):
        """Move the focus of the client that has a name, as a window does when its person goes to another pane."""
        serial, at = self.serial(), len(self.named.frames)
        self.named.send(SET_FOCUSED_PANE, key_client.leb(pane), serial)
        answer = until(lambda: next((f for f in self.named.frames[at:] if f[1] == serial), None), 30,
                       'the server did not answer to a change of focus')
        if answer[2] == key_client.ERROR_RESPONSE:
            raise CannotTell('the server refused a change of focus')

    def prepare(self, condition):
        """Put the server and the program in one of CONDITIONS, with an empty row to type on."""
        wanted = CONDITIONS[condition]
        if role_of(self.process.pid) != (ON_SCREEN if wanted['option'] else NO_ROLE):
            self.switch(wanted['option'])
        # Only what the probe itself has raised is lowered here: a server that forgets to do so has to show.
        if self.by_hand:
            set_role(self.pid, NO_ROLE)
        self.focus(self.typed if wanted['named'] else self.other)
        self.sender = self.named if wanted['named'] else self.nameless
        if not wanted['named']:
            with contextlib.suppress(CannotTell):  # the slice then shows the wrong role
                until(lambda: role_of(self.pid) == NO_ROLE, 5, '')
        self.by_hand = condition == 'by-hand'
        if self.by_hand:
            set_role(self.pid, ON_SCREEN)
        self.control('u')

    def control(self, letter):
        # codec::SendKeyDown as in the harness's key(), with the modifier Control.
        leb = key_client.leb
        self.sender.send(key_client.SEND_KEY_DOWN, leb(self.typed) + b'\0' + leb(ord(letter)) + leb(1 << 3)
                         + leb(int(time.time() * 1000)), self.serial())

    def nice_values(self):
        """The nice value of the probe, of the server and of the programs in its panes. Stops unless all are 0: a shell
        can start a background job with another one (zsh 5.9 gives 5), and every time measured then means less."""
        values = {'probe': os.getpriority(os.PRIO_PROCESS, 0),
                  'server': os.getpriority(os.PRIO_PROCESS, self.process.pid),
                  'program': os.getpriority(os.PRIO_PROCESS, self.pid),
                  'panes': [os.getpriority(os.PRIO_PROCESS, pid) for pid in children_of(self.process.pid)]}
        if values != {'probe': 0, 'server': 0, 'program': 0, 'panes': [0, 0]}:
            raise CannotTell(f'the nice values are not all 0: {values}')
        return values

    def start_build(self):
        self.sender.send(key_client.SEND_KEY_DOWN, key_client.key(self.typed, '!'), self.serial())

    def word(self, length):
        return ''.join(next(self.words)) + ''.join(random.choices(ALPHABET, k=length))

    def lead_in(self, word, limit):
        """Type the first letters of a word and wait until they are on the screen."""
        typing = Typing(self, word)
        for letter in word[:LEAD]:
            typing.press(letter)
            time.sleep(0.05)
        until(lambda: self.running() and typing.read() >= LEAD, limit, 'the program did not show what was typed')
        return typing

    def check_raised(self, condition):
        """Stop when a server that should have raised the program by now did not: its times would look like no gain."""
        if condition != 'on' or role_of(self.pid) == ON_SCREEN:
            return
        front = int(harness.output_of('ps', '-o', 'tpgid=', '-p', self.pid))
        why = ('The program is the one in front of its pane, so this server does not raise programs.'
               if front == self.pid else
               f'Process {front} is in front of the pane, not the program {self.pid} that the probe watches.')
        raise NotRaised(
            'the server did not raise the program in an `on` slice, so there is nothing to measure. After letters '
            f'from a client that had its focus in the pane, the program reads role {role_of(self.pid)}, not '
            f'{ON_SCREEN}; the server itself reads {role_of(self.process.pid)}. {why}')

    def wait_until_ready(self, limit, goes_quiet=True):
        """Wait until the program itself shows what is typed, and its start no longer takes CPU time."""
        name = harness.output_of('ps', '-o', 'tty=', '-p', self.pid).strip()
        terminal = os.open('/dev/' + name, os.O_RDONLY | os.O_NOCTTY | os.O_NONBLOCK)
        try:
            # Before that the terminal shows each letter by itself, and faster than any program.
            until(lambda: self.running() and not termios.tcgetattr(terminal)[3] & (termios.ECHO | termios.ICANON),
                  limit, 'the program did not take over its terminal')
        finally:
            os.close(terminal)
        deadline = time.monotonic() + limit
        while True:
            # A program can have its terminal before it takes letters from it.
            try:
                self.lead_in(self.word(0), 5)
                break
            except CannotTell:
                if time.monotonic() > deadline:
                    raise
                self.control('u')

        def used():
            return sum(thread[1] for thread in harness.threads_of(self.pid))
        deadline, before = time.monotonic() + limit, used()
        while goes_quiet:
            time.sleep(2)
            now = used()
            if now - before < 0.1:
                break
            if time.monotonic() > deadline:
                raise CannotTell('the program did not become quiet after its start')
            before = now

    def end(self):
        started = descendants_of(self.process.pid)
        self.process.terminate()
        try:
            self.process.wait(20)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait(20)
        # The programs lose their terminal with the server; one that stays is ended by its pid.
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline and any(map(harness.alive, started)):
            time.sleep(0.2)
        for pid in filter(harness.alive, started):
            with contextlib.suppress(ProcessLookupError):
                os.kill(pid, signal.SIGKILL)

    def close(self):
        self.stack.close()


SET_FOCUSED_PANE = 45  # codec/src/lib.rs


def type_slice(server, condition, options):
    """One slice of steady typing. The letters come at their own pace, however long the program takes to show them."""
    server.prepare(condition)
    time.sleep(options.settle)
    count = round(options.seconds * options.keys)
    typing = server.lead_in(server.word(count), 60)
    server.check_raised(condition)
    loads, roles = [harness.load()], [role_of(server.pid)]
    with harness.running(server.helper, 'watch', server.pid, stdout=subprocess.PIPE, text=True) as watcher:
        begun = time.monotonic() + 0.3
        for index, letter in enumerate(typing.word[LEAD:]):
            time.sleep(max(0, begun + index / options.keys - time.monotonic()))
            typing.press(letter)
        watcher.send_signal(signal.SIGTERM)
        main_thread = json.loads(watcher.stdout.readline())
    with contextlib.suppress(CannotTell):  # a letter that did not come counts as GAVE_UP_MS
        until(lambda: typing.read() == len(typing.word), GAVE_UP_MS / 1000, '')
    loads.append(harness.load())
    roles.append(role_of(server.pid))
    return {'condition': condition, 'loads': loads, 'roles': roles, 'main_thread': main_thread,
            'letters': typing.times()}


def shown(record):
    return [GAVE_UP_MS if letter['shown_ms'] is None else letter['shown_ms'] for letter in record['letters']]


def late(values):
    return sum(value > LATE_MS for value in values)


def row(name, values):
    return (f'{name:<18}{len(values):>5}{statistics.median(values):>8.0f}{harness.percentile(values, .95):>8.0f}'
            f'{max(values):>8.0f}{statistics.fmean(values):>8.0f}{late(values):>6}{values.count(GAVE_UP_MS):>6}')


def report(records):
    """The table, and whether the first condition did better than each of the others: True, False, or None for a run
    that cannot tell."""
    names = list(dict.fromkeys(record['name'] for record in records))
    lines = ['ms from a letter to the redraw that shows it',
             f'{"slice":<18}{"keys":>5}{"median":>8}{"p95":>8}{"worst":>8}{"mean":>8}{">100":>6}{"none":>6}'
             f'{"load":>6}{"role":>6}{"prio":>6}{"has cpu":>9}{"wants":>7}{"reply":>7}']
    for record in records:
        thread = record['main_thread']
        priority = max(thread['priorities'], key=thread['priorities'].get)
        roles = '/'.join(map(str, dict.fromkeys(record['roles'])))
        replies = [letter['reply_ms'] for letter in record['letters'] if letter['reply_ms'] is not None]
        lines.append(row(f'{record["round"]} {record["name"]}', shown(record)) + (
            f'{statistics.fmean(record["loads"]):>6.0f}{roles:>6}{priority:>6}{thread["cpu"]:>9.0%}'
            f'{thread["wants_or_has_cpu"]:>7.0%}{statistics.median(replies) if replies else float("nan"):>7.1f}')
            + (f'  load under {LOW_LOAD}' if min(record['loads']) < LOW_LOAD else ''))
    rounds = {}
    for record in records:
        rounds.setdefault(record['round'], {})[record['name']] = record
    usable = [entry for entry in rounds.values()
              if len(entry) == len(names) and min(min(r['loads']) for r in entry.values()) >= LOW_LOAD]
    lines += ['', f'all slices of the {len(usable)} complete rounds at a load of {LOW_LOAD} or more']
    if not usable:
        return '\n'.join(lines + ['none']), None
    everything = {name: [value for entry in usable for value in shown(entry[name])] for name in names}
    lines += [row(name, everything[name]) for name in names]

    verdicts = []
    wrong = [r for r in records if set(r['roles']) != {CONDITIONS[r['condition']]['role']}]
    for record in wrong:
        lines.append(f'WRONG ROLE: round {record["round"]} {record["name"]} read {record["roles"]}, '
                     f'expected {CONDITIONS[record["condition"]]["role"]}')
        verdicts.append(False)
    first, what = names[0], records[0]['part']
    for other in names[1:]:
        medians = [(statistics.median(shown(entry[first])), statistics.median(shown(entry[other]))) for entry in usable]
        times = statistics.median(everything[other]) / statistics.median(everything[first])
        counts = [(late(shown(entry[first])), late(shown(entry[other]))) for entry in usable]
        mine, others = (sum(column) for column in zip(*counts))
        fewer, more = sum(a < b for a, b in counts), sum(a > b for a, b in counts)
        line = (f'{first} against {other}: median {times:.1f} times lower, single rounds '
                f'{min(b / a for a, b in medians):.1f} to {max(b / a for a, b in medians):.1f}')
        if len(usable) > 1:
            f = harness.ratio(*zip(*medians))
            line += f', 95% of resampled rounds {f["low"]:.1f} to {f["high"]:.1f}'
        line += (f'; over {LATE_MS} ms {mine} against {others}, fewer in {fewer} of {len(usable)} rounds, '
                 f'more in {more}')
        if what == 'stand-in':
            verdict = times >= BAR if len(usable) >= FEWEST_ROUNDS else None
        elif max(mine, others) < FEWEST_LATE:
            verdict = None
        elif mine >= others:
            verdict = False
        else:
            # Two equal programs differ by chance too. The sign test says how often they differ like this.
            decided = fewer + more
            chance = sum(math.comb(decided, k) for k in range(more + 1)) / 2 ** decided
            line += f', by chance {chance:.0%} of the time'
            verdict = True if chance <= CHANCE else None
        lines.append(f'{line}: {WORDS[verdict]}')
        verdicts.append(verdict)
    if False in verdicts:
        return '\n'.join(lines), False
    return '\n'.join(lines), None if None in verdicts or not verdicts else True


def named(conditions):
    """Names for the slices of a round, so that one condition can take part twice as its own control."""
    seen = {}
    for condition in conditions:
        seen[condition] = seen.get(condition, 0) + 1
        yield condition, condition if seen[condition] == 1 else f'{condition} ({seen[condition]})'


def compare(server, options, out):
    turns = list(named(options.conditions))
    records = []
    type_slice(server, options.conditions[-1], options)  # not kept: a session still does work of its start in it
    for number in range(options.rounds):
        # Every other round runs backwards, and each pair of rounds starts one further on, so that no kind of slice is
        # always the first or always after the same one.
        shift = number // 2 % len(turns)
        for condition, name in (turns[shift:] + turns[:shift])[::-1 if number % 2 else 1]:
            record = dict(type_slice(server, condition, options), part=options.part, round=number, name=name,
                          clock=time.strftime('%H:%M:%S'))
            records.append(record)
            out.write(json.dumps(record) + '\n')
            out.flush()
            print(f'{record["clock"]} round {number} {name}: median {statistics.median(shown(record)):.0f} ms, '
                  f'{late(shown(record))} of {len(record["letters"])} over {LATE_MS} ms, load {record["loads"][1]}',
                  flush=True)
    return records


def watch_build(server, options, out):
    """Type while a build runs that the program itself started, and read the role of every process of the build."""
    condition = options.conditions[0]
    server.prepare(condition)
    time.sleep(options.settle)
    word = server.word(90)
    typing = server.lead_in(word, 60)
    server.check_raised(condition)
    processes, own_roles = {}, []
    begun = time.monotonic()
    loads = [harness.load()]
    server.start_build()
    started = None
    for letter in word[LEAD:]:
        typing.press(letter)
        next_letter = time.monotonic() + 1 / options.keys
        while time.monotonic() < next_letter:
            running = descendants_of(server.pid)
            for pid in running:
                role = role_of(pid)
                if role is None:
                    continue
                entry = processes.setdefault(pid, {'names': [], 'roles': {}})
                name = name_of(pid)
                if name and name not in entry['names']:
                    entry['names'].append(name)
                entry['roles'][role] = entry['roles'].get(role, 0) + 1
            if running:
                started = started or time.monotonic()
                own_roles.append(role_of(server.pid))
            time.sleep(0.01)
        if started and not descendants_of(server.pid):
            break
    ended = time.monotonic()
    loads.append(harness.load())
    with contextlib.suppress(CannotTell):
        until(lambda: typing.read() >= len(typing.sent), GAVE_UP_MS / 1000, '')
    record = {'part': 'build', 'condition': condition, 'loads': loads, 'own_roles': sorted(set(own_roles)),
              'readings': len(own_roles), 'seconds': round(ended - (started or begun), 1),
              'finished': bool(started) and not descendants_of(server.pid),
              'processes': [dict(entry, pid=pid) for pid, entry in processes.items()], 'letters': typing.times()}
    out.write(json.dumps(record) + '\n')
    return [record]


def report_build(records):
    record, = records
    kinds = {}
    for process in record['processes']:
        kind = kinds.setdefault(' > '.join(process['names']) or '?', [0, 0, {}])
        kind[0] += 1
        for role, count in process['roles'].items():
            kind[1] += count
            kind[2][int(role)] = kind[2].get(int(role), 0) + count
    lines = [f'a build started by the program, {record["seconds"]} s, load {record["loads"][0]:.0f} to '
             f'{record["loads"][1]:.0f}' + (f', load under {LOW_LOAD}' if min(record['loads']) < LOW_LOAD else ''),
             f'{"processes":<34}{"count":>6}{"readings":>10}  roles read']
    lines += [f'{name:<34}{count:>6}{readings:>10}  {", ".join(map(str, sorted(roles)))}'
              for name, (count, readings, roles) in kinds.items()]
    lines.append(f'the program itself, in the same {record["readings"]} rounds of reading: '
                 f'{", ".join(map(str, record["own_roles"]))}')
    values = shown(record)
    lines.append(f'{len(values)} letters typed meanwhile, median {statistics.median(values):.0f} ms, '
                 f'{late(values)} over {LATE_MS} ms')
    compilers = sum(count for name, (count, *_) in kinds.items() if re.search(r'\b(cc|clang|rustc|cc1)\b', name))
    if record['own_roles'] != [CONDITIONS[record['condition']]['role']]:
        return '\n'.join(lines + ['WRONG ROLE: the program was not raised while its build ran']), False
    if any(set(roles) != {NO_ROLE} for *_, roles in kinds.values()):
        return '\n'.join(lines + ['WRONG ROLE: a process of the build has a role']), False
    if not record['finished'] or not compilers:
        return '\n'.join(lines + ['the build did not run to its end, or no compiler was seen']), None
    return '\n'.join(lines), True


def claude(options):
    """The shell lines that start a fresh Claude Code session, which nobody else sees or writes to."""
    config, folder = options.claude_config.resolve(), options.folder.resolve()
    projects = json.loads((config / '.claude.json').read_text()).get('projects', {})
    if not projects.get(str(folder), {}).get('hasTrustDialogAccepted'):
        sys.exit(f'{config} does not trust {folder}: a session there would wait for an answer')
    return shell(['env', f'HOME={os.environ["HOME"]}', f'CLAUDE_CONFIG_DIR={config}', find_claude(options),
                  '--strict-mcp-config', '--settings', json.dumps(CLAUDE_SETTINGS)], folder)


def busy_claude(options, realm, stack):
    """The shell lines that start a Claude Code session at work. A program on this machine answers it in place of a
    model, macOS lets it connect to nothing else, and it has a profile of its own without anybody's login."""
    profile, folder = realm / 'profile', realm / 'project'
    profile.mkdir()
    folder.mkdir()
    (folder / 'notes.txt').write_text(''.join(f'line {i} of a file that the session reads\n' for i in range(300)))
    (profile / '.claude.json').write_text(json.dumps({
        'hasCompletedOnboarding': True, 'theme': 'dark',
        'projects': {str(folder): {'hasTrustDialogAccepted': True, 'hasCompletedProjectOnboarding': True}}}))
    model = stack.enter_context(harness.running(sys.executable, HERE / 'model.py', folder / 'notes.txt',
                                                stdout=subprocess.PIPE, text=True))
    port = int(model.stdout.readline())
    program = find_claude(options)
    only_here = ('(version 1)(allow default)(deny network-outbound)'
                 f'(allow network-outbound (remote ip "localhost:{port}"))')
    return shell(['env', f'HOME={os.environ["HOME"]}', f'CLAUDE_CONFIG_DIR={profile}',
                  f'ANTHROPIC_BASE_URL=http://127.0.0.1:{port}', 'ANTHROPIC_AUTH_TOKEN=none',
                  'CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1', 'sandbox-exec', '-p', only_here,
                  program, '--strict-mcp-config', '--settings',
                  json.dumps(dict(CLAUDE_SETTINGS, tui='fullscreen')), 'work'], folder)


def find_claude(options):
    program = shutil.which('claude')
    if not program:
        sys.exit('there is no claude on PATH')
    options.version = harness.output_of(program, '--version').strip()
    return program


def shell(command, folder='/'):
    return f'cd {shlex.quote(str(folder))} && exec ' + ' '.join(shlex.quote(str(part)) for part in command) + '\n'


def run(options):
    options.output.mkdir(parents=True, exist_ok=True)
    path = options.output / f'{options.part}.jsonl'
    if path.exists():
        sys.exit(f'{path} is there already: name a new --output')
    with contextlib.ExitStack() as stack:
        realm = Path(tempfile.mkdtemp(prefix='vtp.', dir='/private/tmp'))
        stack.callback(shutil.rmtree, realm, ignore_errors=True)
        helper = realm / 'helper'
        harness.output_of('cc', '-O2', '-o', helper, options.harness / 'helper.c')
        if options.part == 'claude':
            program = claude(options)
        elif options.part == 'busy-claude':
            program = busy_claude(options, realm, stack)
        else:
            harness.output_of('cc', '-O2', '-o', realm / 'program', HERE / 'program.c')
            program = shell([realm / 'program', options.cpu_ms, options.build])
        log = stack.enter_context((options.output / f'{options.part}.server.log').open('w'))
        out = stack.enter_context(path.open('w'))
        out.write(json.dumps({
            'part': options.part, 'started': time.strftime('%Y-%m-%d %H:%M:%S %Z'), 'cores': os.cpu_count(),
            'macos': platform.mac_ver()[0], 'server': harness.output_of(options.server, '--version').strip(),
            'server_sha256': hashlib.sha256(options.server.read_bytes()).hexdigest(),
            'program': options.version, 'conditions': options.conditions, 'keys_per_s': options.keys,
            'seconds': options.seconds, 'cpu_ms': options.cpu_ms}) + '\n')
        server = Server(options.server, program, realm, helper, log)
        stack.callback(server.close)
        server.wait_until_ready(120, goes_quiet=options.part != 'busy-claude')
        nice = server.nice_values()
        out.write(json.dumps({'nice': nice}) + '\n')
        print(f'{harness.output_of(options.server, "--version").strip()} ready after '
              f'{time.monotonic() - options.begun:.0f} s, nice {nice}', flush=True)
        records = (watch_build if options.part == 'build' else compare)(server, options, out)
    return records


def judge(records):
    text, verdict = (report_build if records[0]['part'] == 'build' else report)(records)
    print('\n' + text)
    print(WORDS[verdict])
    return {True: 0, False: 1, None: 3}[verdict]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('part', choices=('stand-in', 'claude', 'busy-claude', 'build', 'report'))
    parser.add_argument('file', nargs='?', type=Path, help='report: a run\'s .jsonl file, to print its result again')
    parser.add_argument('--server', type=Path, help='the wezterm-mux-server to test, a release build')
    parser.add_argument('--output', type=Path, help='a folder for this run')
    parser.add_argument('--conditions', type=lambda value: value.split(','),
                        help='what the slices take turns in, the first one judged against the others: '
                             + ', '.join(CONDITIONS) + '; name one twice to see what chance alone does')
    parser.add_argument('--rounds', type=int, help='4, and 6 with a Claude Code session')
    parser.add_argument('--seconds', type=float, default=6, help='typing time of one slice')
    parser.add_argument('--settle', type=float, default=0.7, help='time between a switch and the first letter')
    parser.add_argument('--keys', type=float, default=8, help='letters a second')
    parser.add_argument('--cpu-ms', type=float, default=25, help='CPU time of one redraw of the stand-in')
    parser.add_argument('--build', default=BUILD, help='the shell command that the stand-in starts')
    parser.add_argument('--folder', type=Path, default=Path.cwd(), help='claude: a folder that its profile trusts')
    parser.add_argument('--claude-config', type=Path,
                        default=Path(os.environ.get('CLAUDE_CONFIG_DIR', Path.home() / '.claude')))
    parser.add_argument('--harness', type=Path, default=HERE.parent / 'key-latency-harness')
    options = parser.parse_args()
    options.begun, options.version = time.monotonic(), None
    load_harness(options.harness.resolve())
    if options.part == 'report':
        if not options.file:
            parser.error('name the .jsonl file of a run')
        records = [json.loads(line) for line in options.file.read_text().splitlines()][1:]
        sys.exit(judge([record for record in records if 'part' in record]))
    if not options.server or not options.output:
        parser.error('name a --server and an --output')
    options.server, options.output = options.server.resolve(), options.output.resolve()
    options.rounds = options.rounds or (4 if options.part == 'stand-in' else 6)
    options.conditions = options.conditions or (['on'] if options.part == 'build' else ['on', 'server-only', 'off'])
    if set(options.conditions) - set(CONDITIONS):
        parser.error('the conditions are ' + ', '.join(CONDITIONS))
    if options.part == 'build' and CONDITIONS[options.conditions[0]]['role'] != ON_SCREEN:
        parser.error('a build is watched while its program is raised: on or by-hand')
    if options.part != 'build' and (len(options.conditions) < 2 or options.seconds * options.keys > 90):
        parser.error('name at least two conditions, and at most 90 letters a slice')
    # A stop from outside unwinds like an error, so that every process started here is ended.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    try:
        records = run(options)
    except CannotTell as reason:
        print(f'CANNOT TELL: {reason}')
        sys.exit(3)
    except NotRaised as reason:
        print(f'NOT RAISED: {reason}')
        sys.exit(4)
    sys.exit(judge(records))


if __name__ == '__main__':
    main()
