"""Answers a Claude Code session in place of a model, on this machine only: the session works, and no quota is used.

Prints its port, then serves until its starter ends it. Every turn is some seconds of text, a few words at a time, and
then a call of the Read tool, whose result starts the next turn. The session so goes on until it is stopped.
"""

import http.server
import itertools
import json
import os
import random
import signal
import sys
import threading
import time

TURN_S, PIECES_A_SECOND = 6, 20
WORDS = ('the server reads a line and then waits for `select` to say that there is more of it so **each** pane keeps '
         'its own row of cells while a thread applies what was parsed').split()
FILE = sys.argv[1]
turns = itertools.count(1)


def pieces():
    """Text in the shapes a coding answer has: a heading, prose, a list and a block of code."""
    yield '## Step\n\n'
    for index in range(TURN_S * PIECES_A_SECOND):
        words = ' '.join(random.choices(WORDS, k=4))
        yield {0: '\n\n', 7: '\n- ', 14: '\n- '}.get(index % 40, ' ') + words
        if index % 60 == 59:
            yield '\n\n```rust\nfn row(&self) -> usize {\n    self.rows.len()\n}\n```\n\n'


class Answers(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'

    def log_message(self, *_):
        pass

    def reply(self, body):
        data = json.dumps(body).encode()
        self.send_response(200)
        self.send_header('content-type', 'application/json')
        self.send_header('content-length', str(len(data)))
        self.end_headers()
        if self.command != 'HEAD':
            self.wfile.write(data)

    def do_GET(self):
        self.reply({})

    do_HEAD = do_GET

    def event(self, kind, **fields):
        data = f'event: {kind}\ndata: {json.dumps(dict(type=kind, **fields))}\n\n'.encode()
        self.wfile.write(b'%x\r\n%s\r\n' % (len(data), data))
        self.wfile.flush()

    def block(self, index, start, deltas):
        self.event('content_block_start', index=index, content_block=start)
        for delta in deltas:
            self.event('content_block_delta', index=index, delta=delta)
        self.event('content_block_stop', index=index)

    def text(self):
        due = time.monotonic()
        for piece in pieces():
            yield {'type': 'text_delta', 'text': piece}
            due += 1 / PIECES_A_SECOND
            time.sleep(max(0, due - time.monotonic()))

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers.get('content-length', 0))) or b'{}')
        if 'count_tokens' in self.path:
            return self.reply({'input_tokens': 1000})
        works = any(tool.get('name') == 'Read' for tool in request.get('tools') or [])
        usage = {'input_tokens': 1000, 'output_tokens': 1}
        message = {'id': f'msg_{next(turns)}', 'type': 'message', 'role': 'assistant', 'content': [], 'usage': usage,
                   'model': request.get('model', ''), 'stop_reason': None, 'stop_sequence': None}
        if not request.get('stream'):
            return self.reply(dict(message, content=[{'type': 'text', 'text': 'ok'}], stop_reason='end_turn'))
        self.send_response(200)
        self.send_header('content-type', 'text/event-stream')
        self.send_header('transfer-encoding', 'chunked')
        self.end_headers()
        self.event('message_start', message=message)
        self.block(0, {'type': 'text', 'text': ''}, self.text() if works else [{'type': 'text_delta', 'text': 'ok'}])
        if works:
            self.block(1, {'type': 'tool_use', 'id': f'toolu_{next(turns)}', 'name': 'Read', 'input': {}},
                       [{'type': 'input_json_delta', 'partial_json': json.dumps({'file_path': FILE})}])
        self.event('message_delta', delta={'stop_reason': 'tool_use' if works else 'end_turn', 'stop_sequence': None},
                   usage={'output_tokens': 500})
        self.event('message_stop')
        self.wfile.write(b'0\r\n\r\n')


class Quiet(http.server.ThreadingHTTPServer):
    daemon_threads = True

    def handle_error(self, *_):
        pass  # the session hung up


def follow(starter):
    while os.getppid() == starter:
        time.sleep(1)
    os.kill(os.getpid(), signal.SIGTERM)


if __name__ == '__main__':
    threading.Thread(target=follow, args=(os.getppid(),), daemon=True).start()
    server = Quiet(('127.0.0.1', 0), Answers)
    print(server.server_port, flush=True)
    server.serve_forever()
