"""One mux client that types into a pane and times the reply and the echo of every key.

run.py starts one for each server, as a process of its own so that nothing else the bench does shares its interpreter
lock. Each line on stdin, a JSON object, asks for one slice of typing; the answers on stdout are the words "started" and
"typed" as those happen, then the slice's times as a JSON line. It ends when stdin does.
"""

import argparse
import ctypes
import ctypes.util
import importlib.util
import json
import os
from pathlib import Path
import sys
import time

PUSH_HARNESS = Path(__file__).resolve().parents[1] / 'mux-push-harness/run.py'
spec = importlib.util.spec_from_file_location('mux_push', PUSH_HARNESS)
mux_push = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mux_push)
leb = mux_push.leb

# PDU numbers from codec/src/lib.rs.
ERROR_RESPONSE, UNIT_RESPONSE, SEND_KEY_DOWN, RESIZE = 0, 10, 11, 14
GET_CHANGES, CHANGES, SET_CLIENT_ID = 24, 25, 40
COMPRESSED = 1 << 63
SYSTEM = ctypes.CDLL(None, use_errno=True)
# The role is in XNU's private header (bsd/sys/resource_private.h) and works for an ordinary user on macOS 26.7.1.
PRIO_DARWIN_ROLE, ROLE_UI_FOCAL = 6, 1
QOS_CLASS_USER_INTERACTIVE = 0x21
FIRST_KEY, FIRST_RESIZE = 1000, 1_000_000
LETTERS = 'abcdefghijklmnopqrstuvwxyz'


def raise_process():
    """The role macOS gives the application in front, which lets a user-interactive thread run at priority 47."""
    if SYSTEM.setpriority(PRIO_DARWIN_ROLE, 0, ROLE_UI_FOCAL):
        raise OSError(ctypes.get_errno(), 'setpriority')


def raise_thread():
    """The class of a window's main thread, so that this client's own wait for a CPU stays out of the times."""
    failed = SYSTEM.pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0)
    if failed:
        raise OSError(failed, 'pthread_set_qos_class_self_np')


def decompressor():
    for name in ('/opt/homebrew/lib/libzstd.dylib', ctypes.util.find_library('zstd')):
        if name and Path(name).exists():
            zstd = ctypes.CDLL(name)
            break
    else:
        raise RuntimeError('libzstd is missing: brew install zstd')
    zstd.ZSTD_decompress.restype = zstd.ZSTD_isError.restype = ctypes.c_size_t
    zstd.ZSTD_decompress.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_char_p, ctypes.c_size_t]
    zstd.ZSTD_isError.argtypes = [ctypes.c_size_t]
    room = ctypes.create_string_buffer(1 << 22)

    def decompress(data):
        size = zstd.ZSTD_decompress(room, len(room), data, len(data))
        if zstd.ZSTD_isError(size):
            raise RuntimeError('a pane update did not decompress')
        return room.raw[:size] if size > 1 << 16 else ctypes.string_at(room, size)
    return decompress


def number(data, at):
    value = shift = 0
    while True:
        byte = data[at]
        at += 1
        value |= (byte & 127) << shift
        shift += 7
        if not byte & 128:
            return value, at


class KeyClient(mux_push.Clients):
    """Keeps every frame with its arrival time and decodes nothing until the run is over."""

    def __init__(self, path):
        self.frames = []
        super().__init__(path, 1)
        # The drain thread reads only what select says is there; a full socket must hold a send up, not fail it.
        self.sockets[0].setblocking(True)

    def drain(self):
        try:
            raise_thread()
        except OSError as error:
            self.errors.append(str(error))
            return
        super().drain()

    def parse(self, index):
        arrived = time.monotonic()
        data = self.buffers[index]
        start = 0
        while True:
            try:
                length, body = number(data, start)
                end = body + (length & ~COMPRESSED)
                if end > len(data):
                    break
                serial, at = number(data, body)
                kind, at = number(data, at)
            except IndexError:
                break
            self.frames.append((arrived, serial, kind, bool(length & COMPRESSED), bytes(data[at:end])))
            start = end
        del data[:start]

    def send(self, kind, payload, serial):
        self.sockets[0].sendall(mux_push.frame(kind, payload, serial))


def text(value):
    return leb(len(value)) + value.encode()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--socket', required=True)
    parser.add_argument('--pane', type=int, required=True)
    parser.add_argument('--panes', type=Path, required=True, help='wezterm cli list --format json, for the resizes')
    parser.add_argument('--give-up', type=float, default=20, help='seconds to wait for an expected echo')
    args = parser.parse_args()
    others = [entry for entry in json.loads(args.panes.read_text()) if entry['pane_id'] != args.pane]
    raise_process()
    raise_thread()
    decompress = decompressor()

    client = KeyClient(args.socket)
    identity = text('bench') + text('bench') + leb(os.getpid()) + leb(1) + leb(0) + b'\0'
    client.send(SET_CLIENT_ID, identity + b'\0', 1)
    client.send(GET_CHANGES, leb(args.pane), 2)
    try:
        for line in sys.stdin:
            print(json.dumps(type_slice(client, args, others, decompress, **json.loads(line))), flush=True)
    finally:
        client.close()


def type_slice(client, args, others, decompress, settle, seconds, rate, resize_every):
    # Ends the row the previous slice typed; cat prints it back and leaves the cursor on a fresh one, two rows down.
    _, row = wait_for_cursor(client.frames, args.pane, decompress, args.give_up)
    client.send(SEND_KEY_DOWN, key(args.pane, '\r'), 3)
    row += 2
    wait_for_cursor(client.frames, args.pane, decompress, args.give_up, lambda at: at == (0, row))
    time.sleep(settle)

    client.frames = client.frames[-1:]
    bursts = 0
    keys = []
    print('started', flush=True)
    started = time.monotonic()
    for index in range(int(seconds * rate)):
        due = started + index / rate
        if resize_every and due - started >= (bursts + 0.5) * resize_every:
            bursts += 1
            client.sockets[0].sendall(resizes(others, bursts))
        time.sleep(max(0, due - time.monotonic()))
        payload = key(args.pane, LETTERS[index % len(LETTERS)])
        sent = time.monotonic()
        client.send(SEND_KEY_DOWN, payload, FIRST_KEY + index)
        keys.append((sent, due))
    ended = time.monotonic()
    print('typed', flush=True)

    try:
        wait_for_cursor(client.frames, args.pane, decompress, args.give_up, lambda at: at[0] >= len(keys))
    except TimeoutError:
        pass  # measure() reports a key whose echo did not come as missing.
    if client.errors:
        raise RuntimeError('the drain thread failed: ' + ', '.join(client.errors))
    result = measure(client.frames, keys, args.pane, row, started, ended, decompress)
    return dict(result, resizes=bursts * len(others))


def key(pane, letter):
    # codec::SendKeyDown: the pane, KeyCode::Char, the character, no modifiers, and the time as the input serial.
    return leb(pane) + b'\0' + leb(ord(letter)) + b'\0' + leb(int(time.time() * 1000))


def resizes(entries, burst):
    """codec::Resize for every pane, one row shorter or back to its size, as when a tab bar gains or loses a row."""
    return b''.join(mux_push.frame(RESIZE, b''.join(map(leb, (
        entry['tab_id'], entry['pane_id'], entry['size']['rows'] - burst % 2, entry['size']['cols'],
        entry['size']['pixel_width'], entry['size']['pixel_height'], entry['size']['dpi']))), FIRST_RESIZE + number)
        for number, entry in enumerate(entries))


def cursor(payload):
    pane, at = number(payload, 0)
    x, at = number(payload, at + 1)
    row, _ = number(payload, at)
    # Rows are signed: seven bits a byte, the sign in the last one. They are never negative here.
    return pane, x, row


def wait_for_cursor(frames, pane, decompress, limit, wanted=lambda at: True):
    """The cursor in the pane's latest update, once that is the wanted one."""
    deadline = time.monotonic() + limit
    while time.monotonic() < deadline:
        for _, _, kind, packed, payload in reversed(frames[:]):
            if kind != CHANGES:
                continue
            at_pane, x, row = cursor(decompress(payload) if packed else payload)
            if at_pane == pane:
                if wanted((x, row)):
                    return x, row
                break
        time.sleep(0.2)
    raise TimeoutError(f'the typing pane did not reach the expected cursor within {limit} s')


def shows(payload, typed):
    # A row travels as one string, or as cells: a length, the character and four empty attributes each.
    return typed in payload or b''.join(b'\x01%c\0\0\0\0' % letter for letter in typed) in payload


def measure(frames, keys, pane, typing_row, started, ended, decompress):
    replies, echoes = {}, []
    updates, others, seen = 0, 0, set()
    typed = (LETTERS * (len(keys) // len(LETTERS) + 1))[:len(keys)].encode()
    for arrived, serial, kind, packed, payload in frames:
        if kind == ERROR_RESPONSE:
            raise RuntimeError(f'the server answered request {serial} with an error: {payload[:200]!r}')
        if kind == UNIT_RESPONSE and FIRST_KEY <= serial < FIRST_KEY + len(keys):
            replies[serial - FIRST_KEY] = arrived
        if kind != CHANGES:
            continue
        payload = decompress(payload) if packed else payload
        at_pane, x, row = cursor(payload)
        if started <= arrived <= ended:
            updates += 1
            others += at_pane != pane
            seen.add(at_pane)
        if at_pane != pane or arrived < started:
            continue
        if row != typing_row:
            raise RuntimeError(f'the cursor left the typing row {typing_row} for {row}')
        if x and not shows(payload, typed[:x]):
            raise RuntimeError('an update moved the cursor without the text that was typed')
        while len(echoes) < x:
            echoes.append(arrived)
    return {
        'keys': [{'at': round(sent - started, 4), 'send_late_ms': round((sent - due) * 1000, 3),
                  'reply_ms': round((replies[i] - sent) * 1000, 3) if i in replies else None,
                  'echo_ms': round((echoes[i] - sent) * 1000, 3) if i < len(echoes) else None}
                 for i, (sent, due) in enumerate(keys)],
        'seconds': round(ended - started, 3),
        'updates_per_s': round(updates / (ended - started), 1),
        'other_pane_updates_per_s': round(others / (ended - started), 1),
        'panes_seen': len(seen),
    }


if __name__ == '__main__':
    main()
