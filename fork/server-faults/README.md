# Server fault checks

Each script breaks one thing on a throwaway mux server and then says what survived. It ends with one line, `PASS`, `FAIL`
or `NOT RUN`, and with exit code 0 for `PASS` alone. Every script decides the same four claims beside its own: no pane is
lost, no client hangs (no request over 1 s), no job of the server's main thread takes over 100 ms, and the machine was
under load meanwhile (`--min-load`, default a load average of 100).

```sh
s="--server <folder>/wezterm-mux-server --output target/server-faults"   # zsh: ${=s}
python3 lookup_exit.py $s            # programs exit while the server looks them up
python3 lookup_crash.py $s           # the thread that looks them up panics halfway
python3 client_drop.py $s            # clients go away inside an update
python3 many_panes.py $s             # 500 panes; --panes for fewer
python3 printing_panes.py $s         # ten panes print without a pause, another is typed in, a CPU job runs in one more
python3 switch_flips.py $s           # the raise is switched ten times by the config and ten times from outside
python3 window.py $s --vm --window <folder with an installed wezterm-gui and wezterm>
python3 soak.py $s                   # an hour of use; --minutes 2 for a trial
python3 open_panes.py $s             # panes open one after the other while a client asks; --every 4 --opens 250 for long
python3 slow_request.py $s --subscribe             # not a fault: where the time of slow requests goes
python3 slow_request.py $s --subscribe --others 1  # the same with a second client that asks for updates
python3 compare_servers.py $s --against <folder>/wezterm-mux-server   # not a fault: two servers in turns, see below
```

**Start them so that they run at nice 0.** zsh starts whatever ends in `&` at 5 (its option `BG_NICE`), and the server and
all its programs inherit that. At a load average of 130 a busy program then got a quarter of the CPU that it gets at 0, and
half of 120 new programs took over 50 ms to start, against none (macOS 26.7.1). `ps` shows priority 31 for both. A check
refuses to run at another value, and each result records the value of the server and its programs.

`compare_servers.py` runs two servers at once, with the same panes and a CPU job of their own, and gives work to one at a
time. It says how much of the job gets done beside each, what each uses, and how fast keys show. `--updates 85 --printing
90` redraws 90 panes, 85 times a second in all, instead of ten that print without a pause. `open_panes.py` takes
`--against` too. `--against-role 2` raises the main thread of the other server when it does not do that itself.

In `printing_panes.py`, `slow_request.py` and `compare_servers.py` all panes are tabs of one window, because such panes
share one copy of the settings; panes in windows of their own can hide a wait for it. `printing_panes.py` has two clients that ask for updates, the one that types and one that asks for the panes in turn;
`--one-client` leaves the second one out, as when one window is open. `slow_request.py` needs `--subscribe` on a server
that sends updates only to clients that ask for them: without it nothing is sent, and the run shows nothing.

`--cli` names the `wezterm` that lists the panes, when none lies beside the server. `--role 2` raises the main thread of
a server that does not do that itself. `--vm` runs the same command in the checks VM (`checks-vm`), where every path has
to be inside the shared folder; the load that counts is then the host's. `window.py` opens a window and runs only there.

The output folder gets one JSON file for each run, the server's log, and what the runs of `printing_panes.py` and
`compare_servers.py` found about the CPU job, which add up for the same binaries. In the JSON file, `lock_holders` splits
the slow jobs: those that started a program, and those behind a thread that read the settings.

## Proof that a check can fail

`--plant` does the damage that a check looks for, and the check must then end with 1. Every script takes `lost-pane` (a
pane's program is killed), `hang` (the server is stopped for 2.5 s), `long-job` (the main thread sleeps 0.3 s within a
job; not in `window.py`, see the end) and `server-ends`. Its own damage:

| script | `--plant` | what it stands for |
|---|---|---|
| `lookup_exit.py` | `nothing-exits`, `stuck-lookup` | the fault was never staged; a lookup that never returns |
| `lookup_crash.py` | `nothing-crashes`, `lookups-stop` | the fault was never staged; no lookup after the crash |
| `client_drop.py` | `client-stays` | a connection that is not let go |
| `many_panes.py` | `cannot-open` | no room for another pane |
| `printing_panes.py` | `job-loses` | half of the job's pieces cost twice as much while the raise is on, a loss of a third |
| `switch_flips.py` | `missed-flip` | a flip that does not reach the server |
| `window.py` | `window-ends`, `text-lost` | the window dies; what is typed in one pane does not arrive |
| `soak.py` | `client-stays`, `lines-kept` | open files that grow; memory that grows |

## How it sees into the server

`trace.c` is a library that is loaded into the unchanged binary (`DYLD_INSERT_LIBRARIES`). It stands in front of a few
calls of the system library: taking a lock, waiting for the next task, reading and writing a socket, and asking for a
program's path or folder. From those it tells where each job of the main thread begins and ends, how much of it was a wait
for a lock and how much CPU time, and, for a slow request, whether its bytes lay unread in the socket. Every 4 ms in which
the main thread waits for a lock it also looks at the thread that took the lock last: whether that one runs or wants a CPU,
or waits for another lock itself, and which (`lock_holders` in the JSON file).

The same library stages the two faults of the lookups. For an exit it kills the program in front of the terminal once the
server has begun to ask about it, and answers when its parent has collected it. For a crash it lets the thread's next
reading of the clock fail; `Instant::now()` unwraps that result (Rust 1.94.1), so the thread panics inside the server's own
code, between the lookup and the storing of its answer. Neither needs a change in the server, and the crash works for a
server that starts a thread for each lookup as well as for one that keeps a thread for all.

It needs the binary's symbols and a macOS on Apple silicon; a binary signed with the hardened runtime ignores it. In
`promise::spawn::SimpleExecutor::tick`, the first call must be the one that takes a task from the queue.

## What it takes from the machine

- Panes print, and the CPU job runs, for about a minute at a time and for at most 12 minutes in any hour, counted in
  `spent.jsonl` in the output folder. `SERVER_FAULTS_SPENT` names another file to keep them in, so that several programs
  share one limit. The limit does not hold while nobody has touched keyboard or mouse for half an hour; a run that began
  then stops at the first touch. None starts to print above a load average of 300.
- `soak.py` and `open_panes.py` print nothing and do not count: the soak uses about 0.02 of a core.
- A run during which the machine slept ends with `NOT RUN`.
- 60 terminals stay free for others.
- Every process is ended by its pid, also after a failure; a guard process ends the server when the script is killed.

## What these checks cannot show

- **A small loss of the CPU job.** On a busy machine the job's speed changes by up to ten times from one second to the next.
  One run of a minute gives a 95% range some 30 points wide, and four together still one of 10, so a loss of 5 to 15%
  stays undecided for many runs. `--never-flip` leaves the raise on in every slice and so shows the method's own error.
- **A crash that is no panic.** A thread that reads memory it must not ends the whole server; no check stages that. A panic
  outside the lookup itself, such as in the code that hands the work to the thread, is not staged either.
- **How long a main-thread job takes while a window is connected.** A busy host withholds the CPU from the VM for hundreds
  of milliseconds at a time, and the guest counts that as the job's own time: a job that read one byte took 484 ms, and
  one waited 1.4 s for a lock whose holder had no CPU. In the VM a script therefore prints the longest job and decides
  nothing about it. When the VM had too little CPU for the check as a whole, it ends with `NOT RUN`. The clients of the
  other scripts ask for the same updates as a window, on the machine itself.
- **What a window draws.** `window.py` compares the text that the window holds for each pane. It keeps a picture for a
  person to look at and does not judge it.
- **Real keys.** `window.py` sends text through the window's command socket. A key press goes through the window's own
  handling of input first.
- **The size of real use.** The panes have little scrollback, no images and no splits.
- **500 panes on every machine.** The server needs a terminal, four threads and five files for each pane. A Mac has 511
  terminals for all programs together, so 500 panes need the VM; there one process may have 2048 threads (8 GB of memory),
  which leaves about 40 for everything else. `many_panes.py` says which limit is short, and `--panes` takes fewer.
- The clients run at the priority of a window in front. A window's own threads that read from the server can have less.
