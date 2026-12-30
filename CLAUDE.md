# pro-vi/viterm — a fork that carries patches, not a fork that diverges

This checkout builds the terminal this machine runs — ViTerm is the name of
that terminal, and this fork of wezterm/wezterm is its engine. It is **not** an
upstream contribution checkout, and the workflow in `CONTRIBUTING.md` — commit to a
branch, open a pull request against wezterm/wezterm — describes upstream's
process, not this one. Read this file first.

If you are reading this, you are on the `build` branch. This file, `PATCHES.md`
and `BACKLOG.md` exist only there, on purpose: a unit branch must contain
nothing but its own change. `.inbox/` holds local investigation notes and
`docs/plans/` local plans; both are deliberately untracked.

## Branches

| branch | holds |
|---|---|
| `main` | a pure mirror of `upstream/main`. Never commit here. |
| `unit/<slug>` | one change based on `upstream/main` or the units it needs, written so it could be sent upstream as it stands |
| `build` | `upstream/main` plus `git merge --no-ff` of each active unit, plus the fork-only files. **Every installed engine build comes from here.** |
| `archive/<group>/<slug>` | an earlier branch tip kept for inspection, outside the active ledger |
| upstream branches | branches fetched from the upstream repository |

`PATCHES.md` is the ledger: one row per unit that has a branch, with its base,
side, status, the files it touches, why it exists and the test that proves it. A
unit without a row in that file is a unit nobody will be able to judge in six
months. `BACKLOG.md` holds the units that have no branch yet; an entry moves from
there to the ledger at the moment its branch is created, so the ledger can always
be checked against `git branch --list 'unit/*'`.

A unit's slug names its change. The `pr-<number>-` prefix is kept for an
upstream pull request someone else wrote and we carry (`pr-7871-focus-storm`):
there the number is the identity. A unit of ours keeps its slug when it is sent
upstream; its `PATCHES.md` status records the pull request
(`sent upstream as wezterm/wezterm#N`), and documents always write upstream
issues and pull requests as `wezterm/wezterm#N`, because a bare `#N` on GitHub
resolves to this fork. Commit messages are written for the upstream reader and
may use the bare form.

## Adding a change

The question that decides where a new change goes is **not** what it is about.
It is: *does this need another unit's code in order to compile and work?*

- **No** — and this is the usual answer, even for a change on the same subject
  as an existing unit: branch from `upstream/main`.
- **Yes** — branch from the unit it needs, and name that unit in the `base`
  column of the new unit's ledger row.
  `unit/tab-bar-row-status` is the example: there is no second row to put a
  status on without `unit/tab-bar-rows`.

Before writing a unit for a defect in upstream's code, search wezterm/wezterm
for a pull request that already fixes it, and carry that one as
`pr-<number>-<slug>`: it keeps its author, and `git cherry` retires the unit
when upstream merges it, which a second patch for the same defect cannot do.
Search by the name of the function or type as well as by the symptom
(`gh search issues --repo wezterm/wezterm --include-prs '<name>'`), and read
the pull requests an issue's thread links: a pull request is titled after its
code change, so a search for the symptom can miss it.

`upstream/main` here means the upstream commit `build` stands on,
`git merge-base build upstream/main`. Once a fetch has moved `upstream/main`
past it, cut the unit from that commit: `git merge --no-ff` brings in the
unit's whole history, so a unit cut from the newer `upstream/main` would carry
upstream's new commits into `build` outside a reassembly. Its ledger `base`
still says `upstream/main`, and the next reassembly rebases it with the rest.

Build the unit in a worktree of its own, so `build` stays checked out here. A
new worktree has no compiled target, so clone the profile directories Cargo
reuses from a worktree on the same base (`deps`, `build`, and `.fingerprint`
under `target/debug` or `target/release`, or `cp -cR <that worktree>/target
<new worktree>/target` when that `target/` holds no probe folders). On APFS the
clone takes no extra disk space, and Cargo then rebuilds the workspace crates,
whose paths differ, and reuses the rest: on 2026-11-25 the GUI's debug build
compiled 61 crates, 60 of them the workspace's own, in 2 min 26 s with
`CARGO_BUILD_JOBS=1`.

Before the first build with a cloned target, mark the new worktree's sources as
newer: `git ls-files -z | xargs -0 touch -c`. Cargo compares file times, and a
clone can be newer than the sources just checked out: on 2026-12-24 a build took
the `config` crate of another branch from its cloned target as current. That one
failed to compile; one that compiles would test the other branch's code.

A new worktree also has no submodules, and the build script of `deps/freetype`
then clones them from GitHub during the first build, whole history included, while
the build holds whatever lock it was given: on 2026-12-25 one had not finished
FreeType after 9 minutes. Take them from a worktree that has them, which took
8 seconds:

```bash
o=<that worktree>
git -c protocol.file.allow=always \
  -c submodule.freetype2.url=$o/deps/freetype/freetype2 \
  -c submodule.freetype/libpng.url=$o/deps/freetype/libpng \
  -c submodule.deps/freetype/zlib.url=$o/deps/freetype/zlib \
  -c submodule.harfbuzz/harfbuzz.url=$o/deps/harfbuzz/harfbuzz \
  submodule update --init
git submodule status                         # no line may begin with a minus
```

```bash
git worktree add -b unit/<slug> ~/Development/_worktrees/viterm-<slug> \
  $(git merge-base build upstream/main)      # or off the unit it truly needs
# … one change, one commit, message written for an upstream reader:
#   no mention of bootstrap, ViTerm, this machine, or a plan …
cargo check                                  # the unit must pass on its own
# then, in this checkout, where build is checked out:
git merge --no-ff unit/<slug>
# add its row to PATCHES.md and commit that separately
```

Two rules that are easy to break by accident:

- **Do not commit to `build` directly.** A change that exists only on `build`
  can never be sent upstream and will be lost the next time `build` is
  reassembled. Fork-only files (`AGENTS.md`, `CLAUDE.md`, `PATCHES.md`,
  `BACKLOG.md`, `fork/`) are the sole exception. Engine patches land on `build` only as
  the contents of the `--no-ff` merge commits, conflict resolution included —
  never as a follow-up commit after the merge.
- **Never install a unit-branch build or use it as evidence of what this machine runs.**
  Build a unit branch to run its own tests and collect its upstream-readiness
  evidence on throwaway servers. Its binary omits the other units. After
  merging it, build and verify the integrated `build` branch again.

### A unit that needs several units

A change can need the code of two units that do not depend on each other, and
conflict with neither as text, so that no merge stops to take it.
`unit/pane-shader-modal-focus` is the example: one term that reads a type from
`unit/glsl-pane-shader` and calls a method from `unit/picker-modal`. Inside
either unit it would not compile or would be dead code, and inside a merge
commit on `build` the next reassembly would lose it. Cut such a unit from a
merge of the two:

```bash
git worktree add -b unit/<slug> ~/Development/_worktrees/viterm-<slug> unit/<first>
# in that worktree:
git merge --no-ff unit/<second>
# … then the one change, one commit …
```

Name every prerequisite in the `base` column. Put the new row after all
those units. `fork/reassemble.sh check` verifies the ancestry of each base.
A single prerequisite needs only a stacked branch.

For example, `unit/input-delivery` joins four bases in one merge, then
adds the input change in a single commit. `unit/in-place-gui-update` uses
the same layout for the window features it renders. To inspect either
change alone, run `git diff unit/<slug>^ unit/<slug>`. To inspect the
prerequisites, run `git show -s --format=%P unit/<slug>^`.

When a prerequisite moves, keep the old unit tip available. Merge the
prerequisites in the order written in this unit's `base` cell. Row order
determines when units enter `build`. The cell determines the order of
parents within a unit. Resolve overlaps in a temporary checkout and
check the combined tree. To preserve a single merge, use `git write-tree`
and `git commit-tree` with one `-p` per prerequisite in that cell order.
Start the rebuilt unit from that merge and cherry-pick the unit's own
change. It can go upstream once all prerequisites have landed and its
base is `upstream/main`.

## Ready to send upstream

Units of ours are held back and sent upstream together, at a time the owner
picks. Each one must therefore be in a state where it could go out the day that
decision is made, and the ledger must say which units are. A unit is ready to
send when all of these hold:

1. It is one change, on current `upstream/main`, on the unit it cannot
   compile without, or on a merge of the units it cannot compile without
   (*Adding a change*).
2. Its commit message is written for an upstream reader.
3. On a checkout of the unit branch, `cargo fmt --all -- --check` passes and
   `cargo test` passes for every crate it touches. Upstream's `CONTRIBUTING.md`
   asks for both before a pull request.
4. It adds a test that fails without the change, or its ledger row says in one
   line why no test fits. Upstream asks for tests that cover the change.
5. Behavior a Lua config can see (a new option or method, or a change in what a
   callback receives) is described in `docs/`. Upstream asks for docs when
   behavior changes.
6. The evidence in its proving-test column was taken from a build of the unit
   branch itself, not from `build`, where other units change the result.
7. `fork/upstream/<slug>.md` holds the pull request text: the problem, the
   change, the evidence, how the change was made (saying plainly when an AI
   agent wrote or measured it) and what the owner tested by hand. A maintainer
   asked for exactly that account on wezterm/wezterm#8086.

A unit of ours ends its ledger status in `ready to send` when all seven hold,
and otherwise in `not ready:` followed by the numbers not yet shown to hold
(`not ready: 3 4 6 7`). A number leaves that list only when its check has been
run on the unit branch; a check nobody has run counts as failing. Carried
units, diagnostic units and work in progress carry no marker. Being ready
changes nothing else: nothing is sent until the owner says so.

## Merging units into `build`

`build` is `upstream/main` plus `git merge --no-ff` of each active unit, plus
the fork-only files. Units are never rebased onto `build`.

| situation | do |
|---|---|
| Independent units (both `upstream/main`) | merge in any order |
| PATCHES `base` is another unit | merge the base first |
| PATCHES `base` names several units | merge every listed base first |
| Same-file conflict, both based on `upstream/main` | resolve in that `--no-ff` merge; do not rebase the incoming unit onto the partner |
| Unit tip does not contain current `upstream/main` | rebase onto its PATCHES `base` before merging |
| Unit already merged into `build` needs a fix | a new commit on the unit, merged again; never amend or rebase it (below) |

If a unit based on `upstream/main` conflicts with an already-merged unit
(`tabbar.rs` between a carried tabbar patch and `unit/tab-bar-row-status` is
the example), the merge message names the other unit, the file, and what was
kept from each side. The incoming unit's `PATCHES.md` row notes the conflict
partner and that the resolution is in the merge commit, not in the unit
branch. Rebasing the incoming unit onto the conflict partner to hide the
conflict forges a fake `base`.

Once `build` has merged a unit, fix the unit with `git commit --fixup=<its
commit>` on its branch and merge it again: `build` takes only the new commit.
Amending or rebasing the unit instead leaves `build` holding the earlier
version, so a merge of the rewritten one brings the whole change in again and
conflicts where the two versions differ; a rewritten unit reaches `build` only
through `fork/reassemble.sh`. The next reassembly's autosquash rebase folds the
fixups in (*When upstream moves*). A unit stacked on the fixed one stays where
it is until then, when `fork/reassemble.sh check` reports it behind its base
and it is rebased onto that base before `start`.

Only unit branches are held to `cargo fmt` (criterion 3), so `build` can carry
unformatted lines from earlier merge resolutions: on 2026-12-11
`fancy_tab_bar.rs` held 75, from merge `c86a26209`. Format only the lines a
merge resolves; `rustfmt` or `cargo fmt` over the whole file moves those
earlier lines into this merge commit.

## Toggling a unit

Not a runtime flag. Edit `PATCHES.md` (drop the row, or mark its status "not
merged"), commit that on `build`, then rebuild `build` (below) and the engine. A stacked leaf cannot stay if its base is
dropped. Config defaults (`tab_bar_rows = 1`) turn the behavior off; they do
not drop the merge.

Reconstruct joins on the go. Do not merge an old `build` tip back in to keep
conflict resolutions — that brings dropped units and stale main. The previous
merge commit remains reachable (`reflog`, old SHA); `git show <old-merge>:path`
is a hint only. If hunks changed, re-evaluate. Do not enable `git rerere` as
policy. The one exception is exact identity: when both sides of every
conflicted file are byte-identical to the old merge's two parents, the old
result is the answer, and `fork/reassemble.sh` takes it and says so in the
merge message.

## Building and installing

```bash
cargo build -p wezterm-gui                   # the fast loop, ~15 s incremental
cargo build --release -p wezterm-gui -p wezterm -p wezterm-mux-server -p strip-ansi-escapes
bash ci/deploy.sh                            # packages WezTerm-macos-<tag>/WezTerm.app
e=~/.local/opt/viterm-engine.app
old=$("$e/Contents/MacOS/wezterm" --version | awk '{print $2}')
cp -R WezTerm-macos-<tag>/WezTerm.app "$e.new" &&
  codesign --force --deep --sign provi-codesign "$e.new" &&
  codesign --verify --strict --deep "$e.new" &&
  mv "$e" "$e.prev-$old" &&
  mv "$e.new" "$e" &&
  rm -rf WezTerm-macos-<tag> WezTerm-macos-<tag>.zip
viterm reload-gui --all                      # open windows move to the new engine, panes kept
                                             # (refuses when the window host changed, see below)
```

Package the build before any `cargo test --release` in the same folder, or
build again after it: the tests of `wezterm` link `target/release/wezterm`
anew. On 2026-12-29 the file they left had another size than the one from the
engine's build, under the same version. Queue the build and the tests as two
jobs (`chou run cargo -- …`), because one cargo job runs at a time for all
projects: that night a release build from an empty folder held the place for
40 minutes, on a Mac with no idle core.

`~/.local/opt/viterm-engine.app` is the engine: the binaries ViTerm runs. It is
deliberately not in `~/Applications`, because it is not an app anyone launches —
`~/Applications/ViTerm.app` is, and that one is a small generated launcher which
execs the engine's `wezterm-gui` with `connect human-main`. Both of bootstrap's
launchers (`bin/viterm` and the wrapper generated by `scripts/viterm-install.sh`)
prefer the engine when it exists and fall back to `/Applications/WezTerm.app`
when it does not, so renaming the engine rolls the machine back to a stock
build.

The engine an install replaces is kept as the rollback copy
`~/.local/opt/viterm-engine.app.prev-<its version>`, named by its own
`wezterm --version` so the name says exactly which build a rollback restores;
swapping the names back is the rollback. The new bundle is copied in under
`.new` first, so the engine path is never missing. Keep the three newest copies
(`ls -td ~/.local/opt/viterm-engine.app.prev-*`) and remove the older ones,
except a copy that a running process still uses: a GUI or mux server keeps
running the bundle it started from, and `lsof -c wezterm | grep -F .app.prev-`
lists it under its new name (checked on macOS 26.7.1, 2026-10-19).
`viterm reload-gui --all` replaces each window's GUI and keeps every pane, so
code the GUI runs (the picker, the tab bar) loads without anyone quitting
ViTerm; the mux server stays on the engine it started from until
`viterm restart`, which ends every pane's program (bootstrap 481ea951,
2026-12-10). It replaces the renderer inside each window's host process, so it
answers `reopen_required` when the installed engine was built with a different
host. Then run `viterm reload-gui --reopen`, which replaces the whole window
process, keeps the panes of the mux server, and can lose state only the window
held. It refuses while the window itself runs a program, such as one in an open
command drawer: close that program first (read in bootstrap's
`scripts/viterm-reload-gui.py` as of e01c7223, 2026-12-25). Never keep a
rollback copy under `target/`, which `cargo clean` deletes.

The engine is signed with the fixed local identity `provi-codesign` (a self-signed
code-signing certificate in the login keychain, the one uttr's
`scripts/bundle.sh` also signs with; `security find-identity -v -p codesigning`
lists it) before it takes the engine's name. `ci/deploy.sh` leaves the bundle
ad-hoc signed, and an ad-hoc signature's designated requirement is the hash of
that exact binary (`codesign -d -r-` prints `cdhash H"…"`), so each install
would change the requirement and macOS privacy grants would stop matching.
macOS holds the engine's `wezterm-gui` responsible for a program in a pane, so
that program would be asked again for the microphone and denied screen
recording. Signed with the identity, the requirement is
`identifier "com.github.wez.wezterm" and certificate leaf = H"…"`, which stays
the same from one install to the next (checked on macOS 26.7.1, 2026-10-19).
If the identity is missing, the install stops at `codesign` and the old engine
stays in place. Then stop and ask the owner: signing ad-hoc or with a new
certificate changes the requirement and resets every grant.

Anything a unit adds that the config must ask for — a new config option, a new
Lua method — is passed by those launchers as `--config name=value`, or written
into `configs/wezterm.lua` only after a strict `config_builder` of the running
binary has taken that exact value (`engine_accepts` there). Never set it there
unguarded. The mux server reads that same config file with its own binary, and
`config_builder` is strict by default (`config/src/lua.rs`): an option, or a
field inside one, that the binary does not know fails the whole config, which
falls back to the defaults without a log line and binds the default socket
instead of `human-main.sock`. Checked 2026-10-12: setting an unknown
`fancy_tab_bar_style`, or a known one with an unknown field, dropped a test
config's own key binding, while the probe-guarded write loaded the config on
stock WezTerm, an engine without the field, and one with it.

## Trying a change without disturbing the running session

A throwaway GUI proves a rendering change without touching the mux server, the
attention state or any shell rc file: a config of its own that loads no plugin,
defines no unix domain, and runs `sleep` rather than a shell.

Keep that config in a folder of its own, apart from the harness's log and
other output. WezTerm watches the config file's whole folder (`reload` in
`config/src/lib.rs` adds the file's parent to the watched paths), so a log
written beside the config reloads it at every line. On 2026-12-14, in the
checks VM, a harness that did so had each reload take 0.1 to 1.2 s, and its
paint timeline had to be thrown away (engine `20261212-043040-4dc63606`).

Open it in the checks VM, where its window cannot take the owner's screen or
keyboard focus. `checks-vm` (bootstrap's, on PATH) runs a command in a hidden
macOS virtual machine that shares `~/Development` at the same path and keeps
its own WezTerm state, so a GUI there cannot reach `human-main` either.
`fork/vm-gui/shot.sh` opens the GUI there, waits for its window, prints
`wezterm cli list` from the GUI's own socket, pictures the window and ends the
GUI by its pid:

```bash
checks-vm run --timeout 180 -- fork/vm-gui/shot.sh \
  $PWD/target/debug/wezterm-gui $PWD/target/probe.lua $PWD/target/probe.png
```

What the VM changes, checked 2026-12-07 with a release build of `build` at
758c9fe4, `checks-vm` as of bootstrap 1c66bfbe, and a macOS 26.6.2 guest:

- The GUI creates a window only with `front_end = "WebGpu"` in its config. The
  default, OpenGL, and `Software` stop with `failed to create
  NSOpenGLPixelFormat`. The owner's config also sets WebGpu; say with a result
  which renderer it covers.
- Every path, configs and outputs included, must be inside `~/Development`,
  the only folder the VM shares.
- A Unix socket cannot be made inside that shared folder: binding one fails
  with `Operation not supported (os error 45)`. A harness that keeps its mux
  server's socket in its output folder takes a folder on the guest's own disk
  (`mktemp -d /tmp/<harness>.XXXX`), and the same command copies it into
  `~/Development` before it ends.
- One command holds the VM at a time and the next waits for it, so the steps
  that wait for the GUI and query it run inside that same command, as
  `shot.sh` does. `checks-vm shot <png>` pictures the whole VM screen from the
  host while a command runs.
- The window appeared 3 to 5 s after start on a running VM, and an earlier
  first run took more than 18 s, so wait for the native window to appear in the
  window list before activating the app or sending frontmost input, never a
  fixed time: the control socket opens before any `NSWindow` exists, and
  `activateWithOptions` called then leaves the process in the background.
- Point `wezterm cli` only at the socket of the GUI the command started, with
  `--no-auto-start`: against a socket left by an earlier run it started a mux
  server in the guest.
- A time or memory figure measured in the VM compares only with figures
  measured there.
- A binary replaced at the same path can keep running in its old form in the
  guest: on 2026-12-11 several runs tested the first build of a GUI after the
  host had replaced it. Copy the binary (or the app bundle) to a new path for
  each run.
- Choose the guest's input method before the GUI starts: on 2026-12-11 a
  Shift tap, Ctrl-Space and a TIS select call all failed to switch it while the
  GUI ran.
- A screen recording can start after a harness's scripted keys have already
  run (seen 2026-12-12 with `screencapture -v` and keys posted from JXA); check
  the first frame before trusting a clip.

The harnesses under `fork/` that open a GUI run the same way, as `checks-vm run
-- <the harness command>`; their configs pick WebGpu when `CHECKS_VM` is set,
which the VM sets. On 2026-12-07 the title-coalesce probe ran there in both
modes and the window-name probe's `gui` scenario passed there; the other five
had not been run there.

Open the GUI on the owner's display only when the owner asks to see it there:

```bash
env -u WEZTERM_UNIX_SOCKET -u WEZTERM_PANE \
  ./target/debug/wezterm-gui --config-file /path/to/throwaway.lua start --class probe
```

It opens on whichever display is not showing a fullscreen space, which is
usually the built-in one. `wezterm cli list` against its own socket
(`~/.local/share/wezterm/gui-sock-<pid>`) reports its tabs and pane sizes.
`screencapture` from an agent's shell on the host captures nothing (macOS
26.7.1), so the owner looks at the window. Kill it by the pid you started,
never by pattern.

**Do not attach a second GUI to the live `human-main` mux to preview a change.**
The attention plugin acknowledges markers in the focused window, so a second
GUI can clear an "agent is waiting" state before the human ever sees it.

## When upstream moves

```bash
git fetch upstream
git switch main && git merge --ff-only upstream/main
git rebase upstream/main unit/<each>          # each unit whose base is upstream/main
                                               # and that no other unit is based on
git rebase --update-refs upstream/main unit/<leaf>   # a stack: rebase its last unit,
                                               # the units under it move with it
```

Rebase each unit in a worktree, not in this checkout, so `build` stays checked
out here. Then rebuild `build` with `fork/reassemble.sh`, which reads the unit
list and order from `PATCHES.md` and never touches `build` until `promote`:

```bash
fork/reassemble.sh check      # every unit found, and none behind its base
fork/reassemble.sh start      # build-next = upstream/main + each unit, --no-ff
                              # a new conflict stops it; resolve, commit, run the
                              # `continue` command it prints
fork/reassemble.sh compare    # the tree build-next would change, file by file
git switch build && fork/reassemble.sh promote
git push --force-with-lease=unit/<slug>:<old sha> origin unit/<slug>   # each rebased unit
git push --force-with-lease=build:<old sha> origin build               # promote prints this
```

To verify an unchanged group of units at the end of `build`, run
`fork/reassemble.sh replay <commit>` from a clean checkout. Supply the
first-parent commit just before those merges. Replay keeps that history,
checks the ledger order, unit tips and required ancestors, and builds
`build-next`. The original merges must come first. A later merge of a
`fixup!` commit is accepted only when the unit branch records that same
commit in sequence. Success requires the exact recorded tree. Replay infers
the base from `git merge-base build upstream/main`. If that remote ref
is missing, set `REASSEMBLE_BASE` to the upstream commit already in the
checkpoint. Use `check` and `start` for a changed unit or a new upstream
base.

Keep the entire run in one worktree. If Git stops on a conflict, commit
that merge on the candidate branch, then run the printed command. It
checks both parents, the original build and the input refs. It remembers
a custom `REASSEMBLE_TARGET`. Pick a new branch name outside `main`,
`build` and the `unit`, `archive`, `origin` and `upstream` namespaces.
A failed checkout or an aborted merge does not complete a step. After
an interruption, inspect `git status` and the candidate before starting
over. Preserve any work you need. To abandon a paused merge, first end
the merge in Git. Then move the worktree's saved state aside from
`$(git rev-parse --absolute-git-dir)/reassemble`.
If another merge fails after you committed a resolution, clear
the obstacle and retry the saved command on that same merge. Inspect
the staged paths before committing any partially resolved conflict.

Submodule checkouts stay in place when the recorded revisions change.
Inspect their status after assembly. Do not force them to a different
revision over local work.

Assembly requires Python 3 and Git with `merge-tree --write-tree` (tested
with Git 2.50.1). It checks incoming paths before a switch or merge,
including ignored files. Only the most recent completed run in that
worktree can be promoted. Promotion checks the recorded candidate,
original build and input refs in a Git transaction before updating the
checkout.

Run `python3 fork/test_reassemble.py` for the disposable Git tests.

Read `compare` before promoting. With `upstream/main` and the units unchanged,
the result must be identical; any difference is a fix that lived only in an old
merge commit. Move it into the unit it belongs to (`git commit --fixup` on that
unit, then an autosquash rebase with `--update-refs`) and rebuild again. When
upstream or a unit did change, every line of the difference should be
explained by that change. Then rebuild the engine and prove it as the units'
rows say.

To change one unit after upstream has moved, without taking the new upstream,
name the base: `REASSEMBLE_BASE=$(git merge-base build upstream/main) fork/reassemble.sh start`,
and the same variable for `check`. `build` is then that commit plus the units,
and every unit based on `upstream/main` must already contain it.

A unit based on another unit must never be rebased on its own: that gives it a
private copy of its base's commit, which no longer follows the base when the
base is fixed. When a base unit is amended, move what sits on it with
`git rebase --onto unit/<base> <old tip of base> unit/<slug>`. A stacked unit
can go upstream only after its base has landed, at which point its base becomes
`upstream/main`.

`git cherry upstream/main unit/<slug>` says when a unit has landed upstream
verbatim and can be retired (for a stacked unit it lists the base's commits
first; the unit's own commit is the last line); a unit reworked upstream needs the ledger edited
by hand.

## Where the rest of the story is

- `PATCHES.md` — what each unit is and how it was proven.
- `docs/plans/` — carry and fix plans. This repo is public and plans name
  folders on this machine, so they stay here, untracked (`.git/info/exclude`).
  `build` commits from before 2026-10-28 still track them: checking one out
  overwrites the local copies with the committed ones, and switching back
  deletes them, so copy the folder aside first.
- `.inbox/` — the investigations behind the units, notably the 2026-09-06 note
  tracing the ViTerm freeze to the focus-echo loop and proposing the unit list.
  These are notes, not rules; this file holds the rules. They stay on this
  machine, untracked, because they name hostnames, session ids and pids.
