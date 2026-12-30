# Typed program probe

Shows whether a program that a person types into answers sooner when the mux
server raises it (`mux_server_interactive_priority`, macOS only). One
disposable server with its own socket and home folder runs the program; a
client types eight letters a second into it and times each letter until the
redraw that shows it. Slices of 6 s with the program raised and not raised
take turns, because the load of a Mac changes from one minute to the next.
The probe adds no load of its own: the Mac has to be short of CPU already.

```sh
s=<folder>/wezterm-mux-server       # a release build
python3 fork/typed-program-probe/probe.py stand-in    --server $s --output target/typed/1
python3 fork/typed-program-probe/probe.py claude      --server $s --output target/typed/1 --folder <folder>
python3 fork/typed-program-probe/probe.py busy-claude --server $s --output target/typed/1
python3 fork/typed-program-probe/probe.py build       --server $s --output target/typed/1
```

| part | the program | passes when | takes |
|---|---|---|---|
| `stand-in` | `program.c`, 25 ms of CPU time for each redraw | the median is at least 3 times lower | 1.5 min |
| `claude` | a fresh Claude Code session; `--folder` is one that its profile (`CLAUDE_CONFIG_DIR`) trusts | fewer letters take over 100 ms | 2.5 min |
| `busy-claude` | a Claude Code session at work | the same | 2.5 min |
| `build` | the stand-in, which starts a small `make` while letters come | the program reads role 2, and each process of the build role 0 | 15 s |

| exit | meaning |
|---|---|
| 0 | pass |
| 1 | the bar is missed, or the program lost its role during a slice, or had one where it should not |
| 2 | wrong use |
| 3 | cannot tell: fewer than three rounds at a load of 70 or more, too few letters over 100 ms, or a difference that chance makes more often than once in 16 (sign test over the rounds) |
| 4 | not measured: the server did not raise the program in an `on` slice. It is the wrong server or a wrong setup, not a lack of gain |

A slice at a load under 70 is marked in the table and left out of the result.

## The kinds of slice

`--conditions` names them; the first is judged against each of the others.

| name | option | the program |
|---|---|---|
| `on` | on | raised by the server: the letters come from a client with a name and its focus in that pane, as from a window |
| `server-only` | on | not raised: the same letters come from a client that has sent no name |
| `off` | off | not raised, and neither are the server's own threads |
| `by-hand` | on | raised by the probe with `setpriority`, for a server that does not do it |

The default is `on,server-only,off`. `server-only` is there because the option
also raises the server: only `on` against `server-only` shows what raising the
program brings. The server knows a client by the name in its `SetClientId`, and
the keys of one without a name count for nobody; the focus does not decide,
because a key counts as typing also where its client has not reported it. Both
clients stay connected and get every redraw in every kind of slice, so that the
server does the same work. Every slice checks the role that macOS reports.

## What it can tell apart

Measured with `by-hand`, so these figures are about the probe and not about a
server that raises programs: engine 20261224-214832-1178744d, macOS 26.7.1,
18-core M5 Max, 2026-12-25.

| part | slices | load | median ms | over 100 ms | exit |
|---|---|---|---|---|---|
| `stand-in` | `by-hand,server-only` | 184-241 | 31 and 409 | 0 and 188 of 192 | 0 |
| `stand-in` | `server-only,server-only` | 119-161 | 115 and 128 | 106 and 111 of 192 | 1 |
| `busy-claude` | `by-hand,server-only` | 108-189 | 2 and 2 | 0 and 42 of 288 | 3 |
| `busy-claude` | `server-only,server-only` | 149-204 | 2 and 2 | 3 and 2 of 288 | 3 |

Two equal slices of one round differed by up to 4 times, so read the line over
all rounds. Name a condition twice to see what chance does on the day.

The load average is a poor sign of the moment. In the third run four rounds
showed no difference, and in the fifth, at load 159, the median was 146 ms
against 4. The column `wants` says how short of CPU the program was in a slice:
the share of the time in which its main thread had a CPU or waited for one,
beside the share it had. When late letters come in bursts like these, take more
rounds (`--rounds 12`).

`build` was shown a build that carries a role, and exits 1 on it:

```sh
python3 fork/typed-program-probe/probe.py build --server $s --output target/typed/2 \
  --conditions by-hand --build "taskpolicy -a sh -c 'cc --version; sleep 3'"
```

## The two Claude Code parts

Only the letters q z x j v k w and Control-U are typed, never Enter. The probe
prints times and counts, never what is on the screen. Hooks and MCP servers
are off, and messages from other sessions are refused.

A fresh session needs little CPU: about 1% of a core while typed into. With
2.1.358 at a load of 84 to 190 it had 0 to 3 late letters among 192 to 288 when
not raised, which is too few to judge: expect exit 3 at such a load.

`busy-claude` uses no quota and nobody's login. `model.py` answers the session
in place of a model: text at 20 pieces a second, then a call of the Read tool,
and again. The session has an empty profile of its own, gets its first prompt as an
argument, and runs under `sandbox-exec`, which lets it connect to that one
local port only.

## What it cannot show

- How long a letter takes in a window: the client is not the GUI, and runs at
  the priority of a focused window's main thread.
- A crowded server. This one has two panes; `../key-latency-harness` has 210.
- A long session: the busy one is minutes old and has no agents, no MCP
  servers, no hooks and a short history.

## Running it

It uses `../key-latency-harness` and `../mux-push-harness`, and needs what they
need: Python 3.9, a C compiler and Homebrew's `zstd`. Run it from a terminal,
not over ssh, where a role has no effect (macOS 26.7.1). The probe, the server
and the programs must have the nice value 0: the run stops with exit 3 if one
has another, and writes the values into its file. zsh 5.9 gives nice 5 to a job
started with `&`.

`report <file>.jsonl` prints a result again. Every process is ended by its pid,
also when a run is stopped or killed; a killed run leaves its
`/private/tmp/vtp.*` folder.
