#!/usr/bin/env python3
"""An installed window on the server: a window of another build connects to it, shows every pane, and what is typed in the
window goes to the right pane and comes back. It opens a real window, so it runs in the checks VM only (--vm).

What is typed goes in through the window's own command socket (wezterm cli send-text), from there to the server as the
window's keys do, and back into the window's copy of the pane. No key of the keyboard is pressed."""

import contextlib
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import time

from faultlib import IN_VM, CannotRun, Check, Client, Server, output_of

CATS, ANSWER_S = 6, 10
CONFIG = '''return {
  front_end = 'WebGpu',  -- the only one that opens a window in the VM (macOS 26.6.2 as guest)
  unix_domains = { { name = 'faults', socket_path = '%s', no_serve_automatically = true } },
  default_prog = { '/bin/cat' },
  automatically_reload_config = false,
  window_close_confirmation = 'NeverPrompt',
}
'''
# The number of a window of that process that is on the screen, or nothing.
ON_SCREEN = '''ObjC.import('CoreGraphics');
function run(argv) {
  var all = ObjC.deepUnwrap(ObjC.castRefToObject(
    $.CGWindowListCopyWindowInfo($.kCGWindowListOptionOnScreenOnly, $.kCGNullWindowID)));
  var mine = all.find(function (w) { return w.kCGWindowOwnerPID === parseInt(argv[0], 10) && w.kCGWindowLayer === 0; });
  return mine ? String(mine.kCGWindowNumber) : '';
}'''


class Window:
    def __init__(self, check, server):
        self.check, self.cli = check, check.options.window / 'wezterm'
        (server.home / 'window').mkdir()
        config = server.home / 'window/wezterm.lua'
        config.write_text(CONFIG % server.socket)
        self.environment = {'HOME': str(server.home), 'PATH': '/usr/bin:/bin', 'LANG': 'en_US.UTF-8'}
        self.log = check.output / f'{check.run}.window.log'
        with self.log.open('w') as log:
            self.process = subprocess.Popen(
                [str(check.options.window / 'wezterm-gui'), '--config-file', str(config), 'connect', '--class', 'faults',
                 'faults'], env=self.environment, stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT)
        self.socket = server.home / f'.local/share/wezterm/gui-sock-{self.process.pid}'
        self.slowest = 0

    def ask(self, *arguments):
        begun = time.monotonic()
        try:
            said = subprocess.run(
                [str(self.cli), '--skip-config', 'cli', '--no-auto-start', *map(str, arguments)], capture_output=True,
                env=dict(self.environment, WEZTERM_UNIX_SOCKET=str(self.socket)), stdin=subprocess.DEVNULL, text=True,
                timeout=30).stdout
        except subprocess.TimeoutExpired:
            said = ''
        self.slowest = max(self.slowest, time.monotonic() - begun)
        return said

    def on_screen(self, within):
        deadline = time.monotonic() + within
        while time.monotonic() < deadline and self.process.poll() is None:
            number = subprocess.run(['osascript', '-l', 'JavaScript', '-e', ON_SCREEN, str(self.process.pid)],
                                    capture_output=True, text=True).stdout.strip()
            if number:
                return number
            time.sleep(0.5)
        return None

    def panes(self):
        with contextlib.suppress(json.JSONDecodeError):
            return [pane['pane_id'] for pane in json.loads(self.ask('list', '--format', 'json'))]
        return []

    def end(self):
        self.process.terminate()
        try:
            self.process.wait(10)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()


def words_in(text):
    return re.findall(r'word-\d+', text)


def body(check):
    plant = check.options.plant
    if not IN_VM:
        raise CannotRun('this opens a window; run it with --vm')
    with Server(check, [{'name': 'cat', 'args': ['/bin/cat'], 'count': CATS, 'tab': True},
                        {'name': 'redraw', 'args': ['TOOL', 'redraw', '500'], 'count': 2, 'tab': True}]) as server:
        window = Window(check, server)
        try:
            number = window.on_screen(240)
            check.claim(number, 'the window is on the screen')
            client = Client(server, check.options.seconds, server.running('redraw'), gap_ms=20)
            shown, deadline = [], time.monotonic() + 20
            while len(shown) < len(server.before) and time.monotonic() < deadline:
                shown = window.panes()
                time.sleep(0.3)
            check.common_damage(server, server.running('cat')[-1])
            if plant == 'window-ends':
                window.process.send_signal(signal.SIGKILL)
                window.process.wait()
            sent = {}
            for index, pane in enumerate(shown):
                sent[pane] = f'word-{index}'
                if not (plant == 'text-lost' and index == 1):
                    window.ask('send-text', '--pane-id', pane, '--no-paste', sent[pane] + '\n')
            back, there, deadline = {}, {}, time.monotonic() + ANSWER_S
            while time.monotonic() < deadline:
                # cat prints a line again, so a word that made the whole way is there twice.
                back = {pane: words_in(window.ask('get-text', '--pane-id', pane)) for pane in shown}
                there = {pane: words_in(server.cli('get-text', '--pane-id', pane).stdout) for pane in server.running('cat')}
                if sum(words == 2 * [sent[pane]] for pane, words in back.items()) == CATS:
                    break
            whole = [pane for pane, words in back.items() if words == 2 * [sent[pane]]]
            apart = {tuple(set(words)) for words in there.values() if len(set(words)) == 1}
            if number and window.process.poll() is None:
                time.sleep(3)  # for the window to draw what it has
                check.picture(number)
            now = window.panes()
            client.result()
            complaints = [line for line in window.log.read_text().splitlines() if ' ERROR ' in line]
            check.note(window=output_of(check.options.window / 'wezterm', '--version').strip(),
                       errors_in_the_windows_log=len(complaints), first_errors=complaints[:3])
            check.claim(window.process.poll() is None, 'the window runs')
            check.claim(len(now) == len(server.before), f'the window shows {len(now)} of {len(server.before)} panes')
            check.claim(len(whole) == CATS and len(apart) == CATS,
                        f'what was typed in the window came back in {len(whole)} of {CATS} panes, each its own')
            check.claim(window.slowest <= ANSWER_S,
                        f'the window answers: the slowest of its commands took {window.slowest:.1f} s (limit {ANSWER_S})')
            check.claim_panes(server)
            check.claim_client(client)
            check.claim_jobs(server)
            if IN_VM:
                check.starved(client)
        finally:
            window.end()


def more(parser):
    parser.add_argument('--window', type=Path, required=True,
                        help='the folder with the installed wezterm-gui and wezterm; an app bundle is copied to --output')


def bring(check):
    """The VM sees only the shared folder, so an app from elsewhere is copied into the output folder first."""
    folder = check.options.window.resolve()
    if IN_VM or not check.options.vm or 'Contents' not in folder.parts:
        return
    version = output_of(folder / 'wezterm', '--version').split()[1]  # wezterm-gui does not always know its own
    copy = check.output / f'window-{version}.app'
    if not copy.exists():
        output_of('cp', '-cR', folder.parents[1], copy)
    sys.argv[sys.argv.index('--window') + 1] = str(copy / 'Contents/MacOS')


if __name__ == '__main__':
    check = Check(__doc__, ['window-ends', 'text-lost'], 25, more, unseen=['long-job'])
    bring(check)
    check.main(body)
