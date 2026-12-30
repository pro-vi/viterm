# Key latency harness

Times how long a key takes to come back from a mux server while the CPU is short, and compares servers with each
other. Each server is a throwaway one with its own socket and home folder, 210 panes, about 85 pane updates and five
pane-list requests a second. One client types ten keys a second into a pane that runs `cat` and times two things for
each key: until the server's reply, and until the update that shows the typed character.

```sh
e=~/.local/opt/viterm-engine.app/Contents/MacOS
python3 fork/key-latency-harness/run.py --output target/key-latency/roles \
  --build engine=$e --build raised=$e:raised --build raised-again=$e:raised
python3 fork/key-latency-harness/run.py --output target/key-latency/units \
  --build engine=<folder> --build unit=<another folder>
```

A build is a name and a folder that holds `wezterm-mux-server` and `wezterm`; the first one is the baseline. A
setting after a colon changes one build: `raised` gives the running server an application's role, which takes its main
thread from priority 31 to 46; `background` puts the whole server at priority 4; `lists=N` changes its rate of
pane-list requests. In zsh write `${e}:raised`, because `$e:r` cuts the name.

## How it compares

The Mac's own load is the shortage; the bench adds none. That load changes from one second to the next, so the builds
take turns: 2 s of work, then 8 s of typing, then the next build, in an order that changes every round. The report
sets each build against the baseline of the same round. Name one build twice, as above: what the report says about the
two is the difference the bench cannot tell from chance, and a change smaller than that is not shown by it.

On 2026-12-24, at load 100 to 190 on an 18-core M5 Max with engine 89d52f4d, ten rounds gave these 95% ranges for a
build against itself, until the typed character is shown:

| server's main thread | mean | p95 |
|---|---|---|
| at 46 (`raised`) | 0.89x to 1.39x | 0.82x to 1.92x |
| at 31 | 0.71x to 1.58x | 0.81x to 1.62x |

So ten rounds show a change of the mean by a factor of two, and of p95 only just. Single rounds of the same build
differed by up to 7 times, and one of two equal builds had 10 keys over 100 ms where the other had none: read neither
single rounds nor small counts. Four times the rounds halve the range. The same day the raised main thread came out
7 to 12 times faster than the one at 31, in every round.

A slice takes 10 to 12 s, so ten rounds take about 1 minute 45 seconds for each build, and a server 10 to 20 s to
start. With resizes, or at a higher load, a server at 31 falls behind: its slices then wait up to 20 s for the last
keys, and differ more from each other than the table says.

More sessions with the same `--output` add rounds; give them the same `--panes`. `--report-only` prints the report
again, and `--baseline NAME` sets the others against another build.

Beside the times, each slice records the load, the server's thread count and priorities (`ps -M`), and what its main
thread was doing 200 times a second: how much CPU it got, and how much of the time it wanted one. A main thread that
wants a CPU nearly always and gets a few percent of one has a queue that never empties, and that is when keys take
hundreds of milliseconds.

`--resize-every S` resizes every pane by one row every S seconds, as a tab bar that gains or loses a row does.

## What it takes from the Mac

- At most 12 minutes of running in any hour, counted in `target/key-latency-spent.jsonl`. It does not start a slice
  above load 300 and stops at 350.
- Terminals: a Mac has 511 (`kern.tty.ptmx_max`), and a pane that finds none cannot start. The bench leaves 60 free
  and checks before each server. Builds from the same folder share one server. Two folders need two servers, so each
  gets fewer panes when 210 do not fit, and the first line of the output says how many. Fewer panes are less work for
  the main thread: 3.5% of a core with 120 panes, 5.1% with 180.
- Every process is ended by its pid, also when a run is stopped or fails; a guard process ends the server when the
  runner is killed.

Requirements: Python 3.9, a C compiler and Homebrew's `zstd`.

## In the checks VM

`--conditions as-is,loaded --workers 0,80,0`, run through `checks-vm run`, compares a quiet guest with one that has 80
extra CPU workers. It works only while the Mac leaves the VM its CPU. On 2026-12-24, at load 165 to 200, the VM's
process got 0.24 of a core while its threads wanted 3 to 4, and keys took 39 s without any extra worker. The bench
repeats a fixed piece of work at priority 47 beside each slice and drops the slice when that takes three times its
fastest pass. The harness has not been run in the VM since it was rewritten for the Mac that day.

## What it cannot tell

- How long a key takes in a window: the client is not the GUI, draws nothing, and runs at the priority of a focused
  window's main thread. The GUI's connection threads run at 31.
- What the cost of starting a `wezterm cli list` process adds: the bench sends the same request over a connection of
  its own.
- Anything about panes that print much, long scrollback or images. Each pane has 1,000 rows and redraws three rows
  every two seconds.
