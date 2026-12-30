"""What the fault checks share: a throwaway mux server that can be watched from inside, its panes, and the verdict."""

import argparse
import atexit
import contextlib
import ctypes
import json
import math
import mmap
import os
from pathlib import Path
import plistlib
import random
import re
import shutil
import signal
import statistics
import struct
import subprocess
import sys
import tempfile
import threading
import time
import traceback

HERE = Path(__file__).resolve().parent
# What every check demands: no request without an answer for longer than this, and no main-thread job longer than that.
HANG_MS, JOB_MS = 1000, 100
# What the checks may take of a machine that others use: minutes in any hour, and the load above which no pane starts to print.
MINUTES_AN_HOUR, NO_START_ABOVE = 12, 300
# The minutes do not count while nobody has touched keyboard or mouse for this long.
AWAY_S = 1800
# Terminals left free for everyone else: a Mac has 511 (kern.tty.ptmx_max), and a pane that finds none cannot start.
SPARE_TERMINALS = 60
IN_VM = os.environ.get('CHECKS_VM') == '1'
FRAMES, SLOW, EVENT = 28, 512, struct.Struct('<QQQQII')
EVENT_KINDS = {1: 'read', 2: 'frame', 3: 'job', 4: 'held up'}
SYSTEM = ctypes.CDLL(None, use_errno=True)
# Where a thread stands that reads the settings which all panes share.
SETTINGS = ('Configuration::get', 'TermConfig', 'config::current')
PRIO_DARWIN_ROLE = 6  # bsd/sys/resource_private.h; an ordinary user may set it (macOS 26.7.1)


# The damage that every check must see. See Check.common_damage.
COMMON_DAMAGE = ['lost-pane', 'hang', 'long-job', 'server-ends']


class CannotRun(Exception):
    """The check was not made, which is not a pass."""


class Broken(Exception):
    """The server failed before the check came to its claims."""


class Slow(ctypes.Structure):
    _fields_ = [(name, ctypes.c_uint64) for name in ('at', 'us', 'lock_us', 'cpu_us', 'longest_lock_us')] + [
        (name, ctypes.c_uint64 * FRAMES) for name in ('lock_frames', 'frames', 'holder', 'next_holder')] + [
        (name, ctypes.c_uint64) for name in ('looks', 'holder_waited', 'next_holders', 'holder_seen_us', 'holder_cpu_us',
                                             'holder_least', 'holder_most')]


class Other(ctypes.Structure):
    _fields_ = [('lock', ctypes.c_uint64), ('looks', ctypes.c_uint64), ('frames', ctypes.c_uint64 * FRAMES)]


class Shared(ctypes.Structure):
    """struct Shared of trace.c."""
    _fields_ = [(name, ctypes.c_uint64) for name in (
        'ready', 'slide', 'slow_ms', 'jobs', 'busy_us', 'lock_us', 'longest_us', 'running_since')] + [
        ('hist', ctypes.c_uint64 * 40)] + [(name, ctypes.c_int64) for name in (
            'hold_main_ms', 'exit_in_lookup', 'crash_lookup', 'hold_lookup_ms')] + [
        ('visitor', ctypes.c_char * 32)] + [(name, ctypes.c_uint64) for name in (
            'lookups', 'exited', 'crashed', 'held', 'wait_looks', 'holder_known', 'holder_waited', 'holder_running')] + [
        ('others', Other * 8), ('slow_count', ctypes.c_uint64)] + [
        ('slow', Slow * SLOW)] + [(name, ctypes.c_uint64) for name in (
            'event_count', 'event_room', 'fork_called', 'fork_returned', 'child_ran', 'child_asked', 'child_replaced')]


class ThreadInfo(ctypes.Structure):
    """struct proc_threadinfo of <sys/proc_info.h>."""
    _fields_ = [(name, ctypes.c_uint64) for name in ('user_ns', 'system_ns')] + [(name, ctypes.c_int32) for name in (
        'cpu_usage', 'policy', 'run_state', 'flags', 'sleep_time', 'current', 'priority', 'highest')] + [
        ('name', ctypes.c_char * 64)]


class Process(ctypes.Structure):
    """struct proc_bsdinfo of <sys/proc_info.h>."""
    _fields_ = [(name, ctypes.c_uint32) for name in ('flags', 'status', 'xstatus', 'pid', 'parent')] + [
        ('ids', ctypes.c_uint32 * 7), ('comm', ctypes.c_char * 16), ('name', ctypes.c_char * 32)] + [
        (name, ctypes.c_uint32) for name in ('files', 'group', 'jobs', 'terminal', 'in_front')] + [
        ('nice', ctypes.c_int32), ('started_s', ctypes.c_uint64), ('started_us', ctypes.c_uint64)]


# Asked of the kernel one by one: at a load average of 200 with 3,000 processes, one `ps -ax` took 26 s (macOS 26.7.1).
def children(pid):
    """The processes that this one started and that have not ended."""
    pids, found = (ctypes.c_int32 * 4096)(), []
    count = SYSTEM.proc_listchildpids(pid, pids, ctypes.sizeof(pids))
    for child in pids[:max(0, count)]:
        info = Process()
        size = ctypes.sizeof(info)
        if child and SYSTEM.proc_pidinfo(child, 3, ctypes.c_uint64(0), ctypes.byref(info), size) == size \
                and info.status != 5:  # PROC_PIDTBSDINFO, SZOMB
            found.append(info)
    return found


def terminal(path):
    """The number by which the kernel tells which terminal a process has."""
    try:
        return os.stat(path).st_rdev & 0xffffffff if path else None  # a pane without a program has no terminal
    except FileNotFoundError:
        return None


def path_of(pid):
    path = ctypes.create_string_buffer(4096)
    return path.value.decode() if SYSTEM.proc_pidpath(pid, path, len(path)) > 0 else ''


def threads(pid):
    """(name, priority, CPU seconds) of each thread, the main thread first. The priority is the one it was given, with any
    that another thread lends it, not the one it has decayed to."""
    handles, found = (ctypes.c_uint64 * 8192)(), []
    size = SYSTEM.proc_pidinfo(pid, 6, ctypes.c_uint64(0), handles, ctypes.sizeof(handles))  # PROC_PIDLISTTHREADS
    for index in range(size // 8):
        info = ThreadInfo()
        if SYSTEM.proc_pidinfo(pid, 5, ctypes.c_uint64(handles[index]), ctypes.byref(info),  # PROC_PIDTHREADINFO
                               ctypes.sizeof(info)) == ctypes.sizeof(info):
            found.append(('main' if index == 0 else info.name.decode(), info.priority,
                          (info.user_ns + info.system_ns) / 1e9))
    return found


def cpu_seconds(pid):
    """What a process has used so far, with the threads of it that have ended."""
    info, base = (ctypes.c_uint64 * 12)(), (ctypes.c_uint32 * 2)()  # struct proc_taskinfo of <sys/proc_info.h>
    SYSTEM.mach_timebase_info(base)
    if SYSTEM.proc_pidinfo(pid, 4, ctypes.c_uint64(0), info, 96) != 96:  # PROC_PIDTASKINFO
        return 0.0
    return (info[2] + info[3]) * base[0] / base[1] / 1e9


def clocks():
    """The time of day, a clock that goes on while the machine sleeps, and one that stands still then."""
    return time.time(), *(time.clock_gettime(clock) for clock in (time.CLOCK_MONOTONIC_RAW, time.CLOCK_UPTIME_RAW))


def uptime_us():
    """The clock of trace.c and tool.c."""
    return time.clock_gettime_ns(time.CLOCK_UPTIME_RAW) // 1000


def output_of(*command, **options):
    return subprocess.run([str(part) for part in command], check=True, capture_output=True, text=True, **options).stdout


def untouched_s():
    """Seconds since somebody used the keyboard or the mouse."""
    found = re.search(r'"HIDIdleTime" = (\d+)', output_of('ioreg', '-c', 'IOHIDSystem', '-r', '-d', '1'))
    return int(found[1]) / 1e9 if found else 0


def loss(found):
    """From the logarithm of (with / without) of each turn: the mean loss and the ends of its 95% range."""
    chance = random.Random(1)
    means = sorted(statistics.fmean(chance.choices(found, k=len(found))) for _ in range(4000))
    return tuple(1 - math.exp(value) for value in (statistics.fmean(found), means[3899], means[100]))


def load():
    return round(os.getloadavg()[0])


def alive(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


def tick_addresses(binary):
    """The addresses behind the two calls in SimpleExecutor::tick: the one that takes a task and the one that runs it."""
    if IN_VM:
        return os.environ['FAULTS_TICK']  # the guest has no developer tools
    symbols = sorted((int(line.split()[0], 16), line.split()[2]) for line in output_of('nm', binary).splitlines()
                     if re.match(r'[0-9a-f]+ [tT] ', line))
    for index, (start, name) in enumerate(symbols):
        if 'SimpleExecutor' in name and 'tick' in name:
            end = symbols[index + 1][0]
            break
    else:
        raise CannotRun(f'{binary} has no symbol for SimpleExecutor::tick')
    text = next(line.split() for line in output_of('otool', '-l', binary).replace('\n  ', ' ').splitlines()
                if 'segname __TEXT' in line and 'vmaddr' in line)
    base = int(text[text.index('vmaddr') + 1], 16)
    with open(binary, 'rb') as file:
        file.seek(start - base)
        words = struct.unpack(f'<{(end - start) // 4}I', file.read(end - start))
    take = next(i for i, word in enumerate(words) if word & 0xfc000000 == 0x94000000)  # bl
    # blr; a debug build makes that call another way, and then trace.c only takes longer to see that a job runs.
    run = next((start + 4 * i + 4 for i, word in enumerate(words) if i > take and word & 0xfffffc1f == 0xd63f0000), 0)
    return f'{start + 4 * take + 4:x},{run:x}'


def symbolize(binary, addresses):
    addresses = [address for address in addresses if address]
    if not addresses or IN_VM:
        return addresses  # Check.in_vm names them
    said = output_of('atos', '-o', binary, '-l', '0x100000000', *map(hex, addresses)).splitlines()
    return [re.sub(r'::h[0-9a-f]{16}| \(in .*', '', name) for name in said]


def build(folder):
    """The helper programs, compiled when their source is newer."""
    if IN_VM:
        return HERE  # built on the host, see Check.in_vm
    folder.mkdir(parents=True, exist_ok=True)
    for source, target, options in (('tool.c', 'tool', ['-O2']),
                                    ('trace.c', 'trace.dylib', ['-O2', '-fno-omit-frame-pointer', '-dynamiclib'])):
        if not (folder / target).exists() or (folder / target).stat().st_mtime < (HERE / source).stat().st_mtime:
            fresh = folder / f'{target}.{os.getpid()}'  # another check may be using the one that is there
            output_of('cc', *options, '-Wall', '-o', fresh, HERE / source)
            fresh.replace(folder / target)
    return folder


def free_terminals():
    used = sum(bool(re.fullmatch(r'ttys\d{3}', name)) for name in os.listdir('/dev'))
    return int(output_of('sysctl', '-n', 'kern.tty.ptmx_max')) - used


class Server:
    """A server from one binary with the panes a check asks for, in a folder of its own under /private/tmp."""

    CONFIG = '''local wezterm = require 'wezterm'
local panes = wezterm.json_parse([==[%s]==])
wezterm.on('mux-startup', function()
  local window
  for _, pane in ipairs(panes) do
    for _ = 1, pane.count or 1 do
      if window and pane.tab then
        window:spawn_tab { args = pane.args }
      else
        _, _, window = wezterm.mux.spawn_window { args = pane.args, width = 80, height = 24 }
      end
    end
  end
end)
return {
  %s
  unix_domains = { { name = 'faults', socket_path = '%s' } },
}
'''

    def __init__(self, check, panes, *, events=False, config='automatically_reload_config = false,',
                 slow_ms=50, ready_within=60, binary=None, cli=None, role=None, label=''):
        self.check, self.binary, self.config = check, binary or check.options.server, config
        self.cli_binary, role = cli or check.options.cli, check.options.role if role is None else role
        self.tools = build(check.output / 'build')
        self.wanted = sum(pane.get('count', 1) for pane in panes)
        free, spare = free_terminals(), 0 if IN_VM else SPARE_TERMINALS
        if self.wanted + spare > free:
            raise CannotRun(f'{self.wanted} panes need as many terminals; {free} are free, and {spare} stay so')
        with contextlib.ExitStack() as stack:
            self.home = Path(tempfile.mkdtemp(prefix='msf.', dir='/private/tmp'))
            stack.callback(shutil.rmtree, self.home, ignore_errors=True)
            # Run from a path of its own, so that a leftover can be told from every other program.
            self.tool = Path(shutil.copy2(self.tools / 'tool', self.home / 'tool'))
            for name in ('guest-a', 'guest-b', 'owner'):
                shutil.copy2(self.tool, self.home / name)
            if IN_VM:
                # A program that was replaced at the same path of the shared folder can keep running in its old form.
                self.binary = Path(shutil.copy2(self.binary, self.home / 'wezterm-mux-server'))
            self.socket, self.log = self.home / 'sock', check.output / f'{check.run}{label}.server.log'
            (self.home / 'board').write_bytes(bytes(4096))
            with (self.home / 'board').open('r+b') as file:
                self.board = memoryview(mmap.mmap(file.fileno(), 0)).cast('q')
            size = ctypes.sizeof(Shared) + (EVENT.size * 3_000_000 if events else EVENT.size)
            with (self.home / 'trace').open('w+b') as file:
                file.truncate(size)
                self.map = mmap.mmap(file.fileno(), size)
            self.trace = Shared.from_buffer(self.map)
            self.panes = [dict(pane, args=[str(part).replace('BOARD', str(self.home / 'board'))
                                           .replace('TOOL', str(self.tool)).replace('HOME', str(self.home))
                                           for part in pane['args']]) for pane in panes]
            (self.home / 'config').mkdir()
            self.write_config(config)
            environment = {
                'HOME': str(self.home), 'PATH': '/usr/bin:/bin', 'LANG': 'en_US.UTF-8',
                'DYLD_INSERT_LIBRARIES': str(self.tools / 'trace.dylib'), 'FAULTS_TRACE': str(self.home / 'trace'),
                'FAULTS_TICK': tick_addresses(self.binary), 'FAULTS_SLOW_MS': str(slow_ms),
                'FAULTS_EVENTS': str(int(events))}
            with self.log.open('w') as log:
                self.process = subprocess.Popen(
                    [str(self.binary), '--config-file', str(self.home / 'config/wezterm.lua')], env=environment,
                    stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT, cwd=self.home)
            self.pid, self.before = self.process.pid, {}
            stack.callback(self.end)
            guard = subprocess.Popen([str(self.tool), 'guard', str(self.pid)], stdin=subprocess.DEVNULL)
            stack.callback(lambda: (guard.kill(), guard.wait()))
            deadline = time.monotonic() + ready_within
            while not (self.socket.exists() and self.trace.ready):
                self.must_run()
                if time.monotonic() > deadline:
                    raise CannotRun('the server did not start; see ' + str(self.log))
                time.sleep(0.05)
            while len(self.list(ready_within)) < self.wanted:
                self.must_run()
                if time.monotonic() > deadline:
                    raise CannotRun(f'the server did not reach {self.wanted} panes; see {self.log}')
                time.sleep(0.3)
            self.before = self.panes_now()
            self.must_run()
            if len(self.before) != self.wanted or not all(entry['pid'] for entry in self.before.values()):
                raise CannotRun(f'the panes did not all start their program: {self.before}')
            # The server numbers panes in the order in which the config opens them.
            self.named, ids = {}, iter(sorted(self.before))
            for pane in self.panes:
                for _ in range(pane.get('count', 1)):
                    number = next(ids)
                    if path_of(self.before[number]['pid']).rsplit('/', 1)[-1] != pane['args'][0].rsplit('/', 1)[-1]:
                        raise CannotRun(f'pane {number} does not run {pane["args"]}')
                    self.named.setdefault(pane['name'], []).append(number)
            check.note(**{f'nice_of_the{label.replace("-", "_")}_server_and_its_programs': sorted(
                {os.getpriority(os.PRIO_PROCESS, pid) for pid in (self.pid, *(e['pid'] for e in self.before.values()))})})
            if role is not None:
                self.role(role)
            self.trace.longest_us = 0  # starting the panes is not part of any check
            self.trace.slow_count = self.trace.wait_looks = self.trace.holder_known = 0
            self.trace.holder_waited = self.trace.holder_running = 0
            self.stack = stack.pop_all()

    def __enter__(self):
        return self

    def __exit__(self, *failure):
        self.stack.close()

    def must_run(self):
        if self.process.poll() is not None:
            said = [line for line in self.log.read_text().splitlines() if line and 'RUST_BACKTRACE' not in line]
            raise Broken(f'the server runs: it ended with {self.process.returncode}; its last words: {" ".join(said[-2:])}')

    def write_config(self, config):
        text = self.CONFIG % (json.dumps(self.panes), config, self.socket)
        fresh = self.home / 'wezterm.lua.new'
        fresh.write_text(text)
        fresh.replace(self.home / 'config/wezterm.lua')

    def cli(self, *arguments, within=30):
        return subprocess.run(
            [str(self.cli_binary), '--skip-config', 'cli', '--prefer-mux', '--no-auto-start', *map(str, arguments)],
            env={'HOME': str(self.home), 'PATH': '/usr/bin:/bin', 'WEZTERM_UNIX_SOCKET': str(self.socket)},
            stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=within)

    def list(self, within=30):
        said = self.cli('list', '--format', 'json', within=within)
        return json.loads(said.stdout) if said.returncode == 0 else []

    def panes_now(self, within=30):
        """Every pane the server lists, with the program that the server started on its terminal."""
        programs = {info.terminal: info.pid for info in children(self.pid)}
        return {pane['pane_id']: {'pid': programs.get(terminal(pane['tty_name'])), 'title': pane['title'],
                                  'tty': pane['tty_name'], 'cwd': pane['cwd']} for pane in self.list(within)}

    def running(self, name):
        """The ids of the panes that were opened with this name."""
        return self.named[name]

    def role(self, value):
        """Give the server a role from outside: 2 raises it, 0 takes that back."""
        if SYSTEM.setpriority(PRIO_DARWIN_ROLE, self.pid, value):
            raise CannotRun('the server did not take the role')

    def cpu(self, *names):
        """CPU seconds so far of the main thread, of the whole server, and of the programs of each of these names."""
        return (threads(self.pid)[0][2], cpu_seconds(self.pid),
                *(sum(cpu_seconds(self.before[pane]['pid']) for pane in self.running(name)) for name in names))

    def files(self):
        """How many files the server has open, by kind."""
        kinds = {}
        for line in output_of('lsof', '-nP', '-p', self.pid, '-Ft').splitlines():
            if line.startswith('t'):
                kinds[line[1:]] = kinds.get(line[1:], 0) + 1
        return kinds

    def memory_mb(self):
        said = subprocess.run(['footprint', '-p', str(self.pid)], capture_output=True, text=True).stdout
        found = re.search(r'Footprint: ([\d.]+) (KB|MB|GB)', said)
        return round(float(found[1]) * {'KB': 1 / 1024, 'MB': 1, 'GB': 1024}[found[2]], 1) if found else None

    def events(self):
        count = min(self.trace.event_count, self.trace.event_room)
        start = ctypes.sizeof(Shared)
        # An event's number is taken before its bytes are there, so the last ones can still be empty.
        return [(at, EVENT_KINDS[kind], fd, a, b, c) for at, a, b, c, kind, fd in
                EVENT.iter_unpack(self.map[start:start + count * EVENT.size]) if kind]

    def slow_jobs(self):
        """The main thread's longest jobs over the limit it was started with, all over 50 ms among them, with where it stood."""
        found = []
        slowest = sorted(self.trace.slow[:min(self.trace.slow_count, SLOW)], key=lambda s: -s.us)
        for slow in slowest[:max(5, min(20, sum(s.us > 50_000 for s in slowest)))]:
            found.append({'ms': slow.us / 1000, 'waited_for_locks_ms': slow.lock_us / 1000, 'cpu_ms': slow.cpu_us / 1000,
                          'at': slow.at, 'longest_lock_wait': symbolize(self.binary, slow.lock_frames[:])[:14],
                          'halfway': symbolize(self.binary, slow.frames[:])[:14],
                          'holder': symbolize(self.binary, slow.holder[:])[:14],
                          'holder_watched_ms': slow.holder_seen_us / 1000, 'its_cpu_ms': slow.holder_cpu_us / 1000,
                          'its_priority': [slow.holder_least, slow.holder_most],
                          'looked_at_the_holder': slow.looks, 'it_waited_for_a_lock_itself': slow.holder_waited,
                          'holders_of_that_lock_in_turn': slow.next_holders,
                          'the_first_of_them': symbolize(self.binary, slow.next_holder[:])[:14]})
        return found

    def lock_holders(self):
        """For every job over the limit that the server was started with: how many there were, and what the thread was doing
        that held the lock the main thread waited for, counted in looks at it, one every 2 ms."""
        slow = self.trace.slow[:min(self.trace.slow_count, SLOW)]
        kept = [stack for s in slow for stack in (s.holder, s.next_holder, s.lock_frames, s.frames)] + [
            other.frames for other in self.trace.others]
        names = dict(zip(frames := sorted({frame for stack in kept for frame in stack[:] if frame}),
                         symbolize(self.binary, frames)))

        def in_settings(*stacks):
            return any(part in str(names[frame]) for stack in stacks for frame in stack[:] if frame for part in SETTINGS)
        looks, for_another, where = 0, 0, {}
        for s in slow:
            looks, for_another = looks + s.looks, for_another + s.holder_waited
            stack = [str(names[frame]) for frame in s.holder[:] if frame]
            what = 'not seen' if not s.looks else 'waits for the lock of the settings' if any(
                'config::Configuration::get' in name for name in stack[:8]) else ' < '.join(stack[:4])
            counted = where.setdefault(what, {'jobs': 0, 'looks': 0, 'looks_at_it_waiting_for_a_lock': 0, 'longest_ms': 0})
            counted['jobs'] += 1
            counted['looks'] += s.looks
            counted['looks_at_it_waiting_for_a_lock'] += s.holder_waited
            counted['longest_ms'] = max(counted['longest_ms'], s.us / 1000)
        waits = {'looks_while_the_main_thread_waited': self.trace.wait_looks, 'holder_known': self.trace.holder_known,
                 'holder_had_or_wanted_a_cpu': self.trace.holder_running, 'holder_waited_itself': self.trace.holder_waited,
                 'for': [{'looks': other.looks, 'at': [str(name) for name in symbolize(self.binary, other.frames[:])[3:9]]}
                         for other in sorted(self.trace.others[:], key=lambda other: -other.looks) if other.lock]}
        settings = {'ms_of_jobs_whose_holder_read_them': [s.us / 1000 for s in slow if in_settings(s.holder, s.next_holder)],
                    'ms_of_jobs_that_stood_there_themselves': [s.us / 1000 for s in slow if in_settings(s.lock_frames, s.frames)],
                    'looks_at_a_holder_that_waited_there': sum(o.looks for o in self.trace.others if in_settings(o.frames))}
        starts = [any('Command::spawn' in str(names[frame]) for frame in s.frames[:] if frame) for s in slow]
        starting = {'ms_of_jobs_that_started_a_program': [s.us / 1000 for s, start in zip(slow, starts) if start],
                    'ms_of_all_others': [s.us / 1000 for s, start in zip(slow, starts) if not start]}
        return {'starting_programs': starting, 'settings': settings, 'all_waits': waits, 'jobs_over_the_limit': self.trace.slow_count, 'limit_ms': self.trace.slow_ms,
                'jobs_over_50_ms': sum(s.us > 50_000 for s in slow),
                'jobs_over_100_ms': sum(s.us > 100_000 for s in slow), 'jobs': self.trace.jobs, 'looks': looks,
                'looks_at_a_holder_that_waited_for_another_lock': for_another, 'holder_when_first_seen': where}

    def end(self):
        def descendants(pid):
            for info in children(pid):
                yield info.pid
                yield from descendants(info.pid)
        ours = set(descendants(self.pid)) | {entry['pid'] for entry in self.before.values() if entry['pid']}
        paths = {pid: path_of(pid) for pid in ours}
        if self.process.poll() is None:
            self.process.send_signal(signal.SIGCONT)
            self.process.terminate()
            try:
                self.process.wait(5)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait(20)
        # The programs lose their terminal with the server; one that stays is ended by its pid, if that still names it.
        deadline = time.monotonic() + 5
        while any(alive(pid) and path_of(pid) == path for pid, path in paths.items() if path):
            if time.monotonic() > deadline:
                for pid, path in paths.items():
                    if path and path_of(pid) == path:
                        with contextlib.suppress(ProcessLookupError):
                            os.kill(pid, signal.SIGKILL)
                deadline += 5
            time.sleep(0.2)


class Client:
    """tool.c's client beside a server: one request after the other, each timed."""

    def __init__(self, server, seconds, panes, *, gap_ms=4, give_up=20, subscribe=True):
        self.server, self.give_up, self.path = server, give_up, server.home / f'client-{time.monotonic_ns()}'
        self.seconds, self.ends = seconds, time.monotonic() + seconds
        with self.path.open('w') as out:
            self.process = subprocess.Popen(
                [str(server.tool), 'client', str(server.socket), str(seconds), str(gap_ms), str(give_up),
                 str(int(subscribe)), *map(str, panes)], stdin=subprocess.DEVNULL, stdout=out, stderr=out)

    def asking(self):
        """Whether it still has time to ask; what a check does to the server must fall into that time to be seen."""
        return self.process.poll() is None and time.monotonic() < self.ends

    def result(self):
        self.requests, self.late, said = [], [], []
        try:
            self.process.wait(max(0, self.ends - time.monotonic()) + self.give_up + 10)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
            said.append('nothing, and had to be ended')
        for line in self.path.read_text().splitlines():
            words = line.split()
            if words[0] == 'r' and len(words) == 4:
                self.requests.append(tuple(map(int, words[1:])))
            elif words[0] == 'late' and len(words) == 3:
                self.late.append(tuple(map(int, words[1:])))
            else:
                said.append(line)
        self.said = ' '.join(said)
        return self

    def own_wait(self, start, end):
        """For how long this client was itself kept off a CPU in that time, as far as its second thread saw."""
        return max([min(end, at + by) - max(start, at) for at, by in self.late if at < end and at + by > start] or [0])

    def longest_ms(self):
        """The longest that a request took, less the client's own wait for a CPU; one without a reply counts in full."""
        return max([((got - sent - self.own_wait(sent, got)) if got else self.give_up * 1e6) / 1000
                    for _, sent, got in self.requests] or [float('inf')])


class Check:
    """One check: its options, the claims it decides, and the line and exit code it ends with."""

    def __init__(self, description, plants, seconds=20, more=lambda parser: None, unseen=()):
        parser = argparse.ArgumentParser(description=description)
        parser.add_argument('--server', type=Path, required=True, help='the wezterm-mux-server to check, with its symbols')
        parser.add_argument('--cli', type=Path, help='a wezterm to list panes with (default: the one beside the server)')
        parser.add_argument('--output', type=Path, required=True, help='folder for the results')
        parser.add_argument('--seconds', type=float, default=seconds)
        parser.set_defaults(plant=None)
        if plants:
            parser.add_argument('--plant', choices=plants + [damage for damage in COMMON_DAMAGE if damage not in unseen],
                                help='do this damage on purpose; the check must then fail')
        parser.add_argument('--min-load', type=float, default=100,
                            help='a run at a lower load average has not shown anything about load (default 100)')
        parser.add_argument('--role', type=int, choices=[0, 2],
                            help='give the server this role from outside: 2 for a build that does not raise itself')
        parser.add_argument('--vm', action='store_true', help='run in the checks VM; every path must be inside the shared folder')
        more(parser)
        self.options = parser.parse_args()
        self.options.server = self.options.server.resolve()
        self.options.cli = (self.options.cli or self.options.server.parent / 'wezterm').resolve()
        self.output = self.options.output.resolve()
        self.output.mkdir(parents=True, exist_ok=True)
        self.name = Path(sys.argv[0]).stem
        self.run = os.environ.get('FAULTS_RUN') or (
            f'{self.name}{"-planted-" + self.options.plant if self.options.plant else ""}-{time.strftime("%H%M%S")}')
        self.claims, self.record, self.loads, self.begun = [], {}, [], time.monotonic()
        self.clocks = clocks()
        # Other programs that load the same machine can keep their minutes in the same file, and count these.
        self.spent = Path(os.environ.get('SERVER_FAULTS_SPENT') or self.output / 'spent.jsonl')

    def say(self, *words):
        print(f'{time.monotonic() - self.begun:6.1f}', *words, flush=True)

    def claim(self, holds, text):
        self.claims.append((bool(holds), text))
        self.say('  ' + ('holds ' if holds else 'BROKEN'), text)
        return holds

    def note(self, **facts):
        self.record.update(facts)
        for name, fact in facts.items():
            self.say(f'  {name.replace("_", " ")}:', fact if isinstance(fact, str) else json.dumps(fact))

    def must_be_awake(self):
        """A machine that slept during a check stopped everything in it, so what it then shows is not the server's doing.
        The guest cannot tell; the host that started it does."""
        now = clocks()
        day, going_on, awake = (after - before for after, before in zip(now, self.clocks))
        self.record['clocks_s'] = {'time_of_day': round(day, 3), 'also_asleep': round(going_on, 3), 'awake': round(awake, 3)}
        if not IN_VM and going_on - awake > 1:
            raise CannotRun(f'the machine slept for {going_on - awake:.0f} s of the {going_on:.0f} s')

    def common_damage(self, server, pane):
        """With --plant, one of the faults that no check may miss, done to this pane or to the whole server."""
        plant = self.options.plant
        if plant == 'lost-pane':
            os.kill(server.before[pane]['pid'], signal.SIGKILL)
        elif plant == 'hang':
            os.kill(server.pid, signal.SIGSTOP)
            time.sleep(2.5)
            os.kill(server.pid, signal.SIGCONT)
        elif plant == 'long-job':
            server.trace.hold_main_ms = 300
        elif plant == 'server-ends':
            os.kill(server.pid, signal.SIGKILL)

    def picture(self, window):
        """The window as it is on the screen. A launchd job may not take it, so the program that started the job does."""
        path, folder = self.output / f'{self.run}.png', Path(os.environ['FAULTS_JOB'].split()[1]).parent
        (folder / 'wanted.new').write_text(f'{window} {path}')
        (folder / 'wanted.new').replace(folder / 'wanted')
        deadline = time.monotonic() + 15
        while not path.exists() and time.monotonic() < deadline:
            time.sleep(0.2)
        self.note(picture=str(path) if path.exists() else 'none')

    # The claims of every check.
    def claim_panes(self, server, closed=()):
        """No pane is lost but those that a check closed."""
        self.claim(server.process.poll() is None, 'the server runs')
        now = {}
        if server.process.poll() is None:
            with contextlib.suppress(subprocess.TimeoutExpired):
                now = server.panes_now()
        expected = {pane: entry for pane, entry in server.before.items() if pane not in closed}
        lost = [pane for pane, entry in expected.items() if now.get(pane, {}).get('pid') != entry['pid']]
        self.claim(not lost, f'{len(expected) - len(lost)} of {len(expected)} panes are there with their program')
        if closed:
            self.claim(not set(closed) & set(now), f'the {len(closed)} panes whose program ended are gone')
        return now

    def starved(self, client):
        """In the VM, a failure proves nothing about the server when the host left the VM too little CPU."""
        share = sum(by for _, by in client.late) / 1e6 / client.seconds
        self.note(vm_kept_the_client_off_the_cpu=f'{share:.0%} of its time')
        if share > 0.25 and not all(holds for holds, _ in self.claims):
            raise CannotRun(f'the host left the VM too little CPU: a thread that sleeps for 2 ms was late for {share:.0%} '
                            f'of the time')

    def claim_client(self, client, least=20):
        asked = client.requests
        longest, unanswered = client.longest_ms(), sum(not got for _, _, got in asked)
        spanned = (asked[-1][1] - asked[0][1]) / 1e6 if asked else 0
        self.record['requests'] = len(asked)
        self.claim(not client.said and len(asked) >= least and spanned > 0.8 * client.seconds and not unanswered
                   and longest <= HANG_MS,
                   f'no client hangs: {len(asked)} requests in {spanned:.0f} s, {unanswered} without a reply, the longest '
                   f'{longest:.0f} ms (limit {HANG_MS})' + (f'; the client said: {client.said}' if client.said else ''))

    def claim_jobs(self, server):
        running = server.trace.running_since
        longest = max(server.trace.longest_us, uptime_us() - running if running else 0) / 1000
        self.record.update(jobs=server.trace.jobs, slow_jobs=server.slow_jobs(), lock_holders=server.lock_holders())
        if IN_VM:
            # A host withholds the CPU from the VM for hundreds of milliseconds, in the middle of a system call, of a
            # calculation or of another thread that holds a lock, and the guest counts that as the job's time.
            self.note(main_thread_jobs=f'the longest of {server.trace.jobs} took {longest:.0f} ms, which decides nothing: '
                                       f'the VM cannot tell a slow job from a CPU that its host withheld')
            return
        self.note(jobs_over_50_ms=self.record['lock_holders']['jobs_over_50_ms'],
                  jobs_over_100_ms=self.record['lock_holders']['jobs_over_100_ms'],
                  settings=self.record['lock_holders']['settings'],
                  starting_programs=self.record['lock_holders']['starting_programs'])
        # No jobs at all would mean that they were not seen, not that they were short.
        if not self.claim(server.trace.jobs > 100 and longest <= JOB_MS,
                          f'no main-thread job is long: the longest of {server.trace.jobs} took {longest:.0f} ms '
                          f'(limit {JOB_MS})'):
            for slow in self.record['slow_jobs'][:3]:
                self.say(f'    {slow["ms"]:.0f} ms, of it {slow["waited_for_locks_ms"]:.0f} waiting for locks and '
                         f'{slow["cpu_ms"]:.1f} of CPU; it stood in:', ' < '.join(map(str, slow['halfway'][:9])))
                if slow['looked_at_the_holder']:
                    self.say(f'    the lock was held by: {" < ".join(map(str, slow["holder"][:9]))}; seen '
                             f'{slow["looked_at_the_holder"]} times, {slow["it_waited_for_a_lock_itself"]} of them waiting '
                             f'for another lock, which {slow["holders_of_that_lock_in_turn"]} threads had in turn; watched '
                             f'for {slow["holder_watched_ms"]:.0f} ms, it had a CPU for {slow["its_cpu_ms"]:.1f} of them, '
                             f'at priority {slow["its_priority"]}')

    def room_for(self, seconds):
        """Refuses when panes have printed for too many minutes of this hour already, and says whether they only may go on
        because nobody is at the machine."""
        used, since = 0, time.time() - 3600
        for line in self.spent.read_text().splitlines() if self.spent.exists() else []:
            entry = json.loads(line)
            used += max(0, entry['until'] - max(entry['from'], since)) / 60
        beyond = used + seconds / 60 > MINUTES_AN_HOUR
        if beyond and untouched_s() < AWAY_S:
            raise CannotRun(f'{used:.1f} minutes of the {MINUTES_AN_HOUR} in an hour are used')
        if load() > NO_START_ABOVE:
            raise CannotRun(f'load {load()} is above {NO_START_ABOVE}')
        return beyond

    @contextlib.contextmanager
    def printing(self, server, seconds, *others):
        """Lets the panes print and work for this long at most, and counts the minutes that they do. At the end those of the
        others stop too, if the check let them print."""
        beyond, ended = self.room_for(seconds), threading.Event()
        begun, server.board[0] = time.time(), 1

        def watch():
            while not ended.wait(2):
                if untouched_s() < 10:
                    os.kill(os.getpid(), signal.SIGTERM)
                    return
        if beyond:
            threading.Thread(target=watch, daemon=True).start()
        # Also when the check itself stands still somewhere, the panes stop.
        stop = threading.Timer(seconds + 30, lambda: server.board.__setitem__(0, 0))
        stop.daemon = True
        stop.start()
        try:
            yield
        finally:
            stop.cancel()
            ended.set()
            for each in (server, *others):
                each.board[0] = 0
            self.loads.append(load())
            with self.spent.open('a') as file:
                file.write(json.dumps({'from': begun, 'until': time.time(), 'run': self.run}) + '\n')

    def as_job(self):
        """Run this same command as a launchd job of the guest, pass its output on, and return its exit code. The agent that
        runs commands in the VM holds them at priority 20 (Tart guest agent, macOS 26.6.2), below everything else there,
        and a process cannot lift a limit it was started under."""
        label = f'server-faults.{os.getpid()}'
        with tempfile.TemporaryDirectory(prefix='msf.', dir='/private/tmp') as folder:
            said, code, plist = (Path(folder) / name for name in ('said', 'code', 'job.plist'))
            said.touch()
            names = ('PATH', 'HOME', 'CHECKS_VM', 'FAULTS_RUN', 'FAULTS_TICK', 'PYTHONDONTWRITEBYTECODE')
            plist.write_bytes(plistlib.dumps({
                'Label': label, 'ProgramArguments': [sys.executable, str(Path(sys.argv[0]).resolve()), *sys.argv[1:]],
                'WorkingDirectory': os.getcwd(), 'ProcessType': 'Interactive', 'RunAtLoad': True, 'ExitTimeOut': 60,
                'StandardOutPath': str(said), 'StandardErrorPath': str(said),
                'EnvironmentVariables': {**{name: os.environ[name] for name in names if name in os.environ},
                                         'FAULTS_JOB': f'{os.getpid()} {code}'}}))
            output_of('launchctl', 'bootstrap', f'gui/{os.getuid()}', plist)
            try:
                with said.open() as reader:
                    while not (code.exists() and code.read_text()):
                        sys.stdout.write(reader.read())
                        sys.stdout.flush()
                        if (Path(folder) / 'wanted').exists():
                            number, path = (Path(folder) / 'wanted').read_text().split(' ', 1)
                            subprocess.run(['screencapture', '-x', '-o', f'-l{number}', path])
                            (Path(folder) / 'wanted').unlink()
                        time.sleep(0.5)
                    sys.stdout.write(reader.read())
                return int(code.read_text())
            finally:
                subprocess.run(['launchctl', 'bootout', f'gui/{os.getuid()}/{label}'], capture_output=True)

    def in_vm(self):
        """The same command in the checks VM, whose CPU is this machine's: the load average that counts is the host's."""
        arguments = [argument for argument in sys.argv[1:] if argument != '--vm']
        # From a folder of its own: a file that was replaced on this machine can be missing in the guest, or old.
        folder = Path(shutil.copytree(build(self.output / 'build'), self.output / f'{self.run}.guest'))
        try:
            for script in HERE.glob('*.py'):
                shutil.copy2(script, folder)
            code = subprocess.run(
                ['checks-vm', 'run', '--timeout', '900', '--wait', '7200', '--', 'env', f'FAULTS_RUN={self.run}',
                 f'FAULTS_TICK={tick_addresses(self.options.server)}', 'PYTHONDONTWRITEBYTECODE=1', 'python3',
                 str(folder / Path(sys.argv[0]).name), *arguments, '--min-load', '0'], cwd=folder).returncode
        finally:
            shutil.rmtree(folder, ignore_errors=True)
        result = self.output / f'{self.run}.json'
        if not result.exists():
            raise CannotRun(f'the checks VM ended with {code} and left no result')
        self.record = json.loads(result.read_text())
        if self.record['problem']:
            raise CannotRun('in the VM: ' + self.record['problem'])
        self.claims = [tuple(claim) for claim in self.record['claims'][:-1]]  # the last one is the guest's load
        for slow in self.record.get('slow_jobs', []):
            for stack in ('longest_lock_wait', 'halfway', 'holder', 'the_first_of_them'):
                slow[stack] = symbolize(self.options.server, slow[stack])[:14]

    def main(self, body):
        def stop(number, _):
            raise CannotRun(f'stopped by signal {number}')
        for number in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
            signal.signal(number, stop)
        job = os.environ.get('FAULTS_JOB', '').split()
        if IN_VM and not job:
            sys.exit(self.as_job())
        if job:
            def watch():  # a starter that was killed cannot end the job, so the job ends itself
                while alive(int(job[0])):
                    time.sleep(1)
                os.kill(os.getpid(), signal.SIGTERM)
            threading.Thread(target=watch, daemon=True).start()
            atexit.register(lambda: Path(job[1]).write_text(str(int(verdict != 'PASS'))))
        verdict = 'NOT RUN'
        self.say(f'{self.run}: {output_of(self.options.server, "--version").strip()}')
        problem = None
        self.loads.append(load())
        try:
            if self.options.vm and not IN_VM:
                self.in_vm()
            elif os.nice(0):
                # zsh starts whatever ends in `&` at 5 (its option BG_NICE). At a load average of 130 a program then got a
                # quarter of the CPU, and 60 of 120 new ones took over 50 ms to start, none at 0 (macOS 26.7.1).
                raise CannotRun(f'this check runs at nice {os.nice(0)}, and so would the server and its programs; start it '
                                'from a shell that does not lower it')
            else:
                body(self)
            self.must_be_awake()
            self.loads.append(load())
            self.claim(min(self.loads) >= self.options.min_load,
                       f'it was under load: load average {self.loads[0]} to {self.loads[-1]}')
        except CannotRun as reason:
            problem = str(reason)
        except Broken as reason:
            self.claim(False, str(reason))
        except subprocess.TimeoutExpired as late:
            self.claim(False, f'a command was not answered within {late.timeout:.0f} s: {" ".join(late.cmd)[-80:]}')
        except Exception as error:  # a fault of the check itself still ends with its one line
            traceback.print_exc()
            problem = repr(error)
        broken = [text for holds, text in self.claims if not holds]
        verdict = 'NOT RUN' if problem else 'FAIL' if broken or not self.claims else 'PASS'
        self.record.update(run=self.run, verdict=verdict, problem=problem, loads=self.loads, claims=self.claims,
                           server=str(self.options.server), at=time.strftime('%Y-%m-%d %H:%M:%S %Z'))
        (self.output / f'{self.run}.json').write_text(json.dumps(self.record, indent=1) + '\n')
        if problem:
            print(f'NOT RUN {self.name}: {problem}')
        elif broken:
            print(f'FAIL {self.name}: {len(broken)} of {len(self.claims)} did not survive: ' + '; '.join(broken))
        else:
            print(f'PASS {self.name}: ' + '; '.join(text for _, text in self.claims))
        sys.exit(verdict != 'PASS')
