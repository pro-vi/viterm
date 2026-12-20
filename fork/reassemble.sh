#!/usr/bin/env bash
# Rebuild `build` from upstream/main and the units PATCHES.md lists.
#
#   fork/reassemble.sh check       report each unit: ref, base, staleness
#   fork/reassemble.sh start       build build-next from upstream/main
#   fork/reassemble.sh replay REV  reconstruct an unchanged suffix of build after REV
#   fork/reassemble.sh continue    after resolving and committing a conflicted merge
#   fork/reassemble.sh compare     what build-next changes against build
#   fork/reassemble.sh promote     move build to build-next (build must be checked out)
#
# PATCHES.md is the only list of units. A row whose status says "not merged"
# is skipped; every other row is merged, in ledger order, with `--no-ff`.
# A unit whose base is another unit must come after that unit in the ledger.
# A unit combining several features lists every required base in its column
# and follows all of them. Replay checks only the suffix after a retained
# checkpoint. Use check and start for a new base or any changed unit.
#
# Run in one worktree. A stopped conflict saves its exact merge parents
# there. Only a completed run can be promoted, with unchanged input refs.
# Inspect any failed trial before switching back to build and removing it.
#
# REASSEMBLE_BASE selects the upstream commit for check and start. For
# replay it overrides the inferred merge base, never the replay checkpoint.
# REASSEMBLE_TARGET names the candidate branch. A continuation uses the
# saved name even when the variable is no longer set.
#
# A conflict is resolved for you only when nothing about it is new: every
# conflicted file has, on both sides, exactly the bytes it had in the old
# build's merge of the same unit. That merge's result is then the answer, and
# the merge message says it was reused. Any other conflict stops the run:
# resolve it, commit the merge naming the unit it conflicts with, then run the
# `continue` command the stop message prints. The old merge is printed as a
# hint there, because its resolution was made against different input.
#
# A resolution that exists only in a merge commit is lost by a rebuild; the
# `compare` step is where that shows. Move such a fix into the unit it belongs
# to before promoting.
#
# Fork-only files (FORK_FILES below) are restored from the old build in one
# commit at the end. They exist only on `build`; no unit carries them.
#
# Bash 3.2 on macOS. Python 3 checks incoming paths and keeps a Git ref
# transaction open during promotion. Tested with Git 2.50.1.
set -euo pipefail

FORK_FILES=(AGENTS.md CLAUDE.md PATCHES.md BACKLOG.md fork)
TARGET="${REASSEMBLE_TARGET:-build-next}"
UPSTREAM="${REASSEMBLE_BASE:-upstream/main}"

script="$(cd "$(dirname "$0")" && pwd)/$(basename "$0")"
top="$(git rev-parse --show-toplevel)"
cd "$top"
git_dir="$(git rev-parse --absolute-git-dir)"
state="$git_dir/reassemble"
ready="$git_dir/reassemble-ready"
tmp="$(mktemp -d "$git_dir/reassemble.XXXXXXXX")"
trap 'rm -rf "$tmp"' EXIT
notes="$tmp/notes"
touch "$notes" "$tmp/refs"

die() { printf 'reassemble: %s\n' "$*" >&2; exit 1; }
say() { printf '%s\n' "$*"; }

require_clean() {
  # Switching commits changes the gitlink in the index, but an initialized
  # submodule keeps its own checkout. Always check staged gitlink changes.
  git diff --cached --quiet --ignore-submodules=none || die "index has changes"
  git diff --quiet --ignore-submodules="${1:-none}" || die "working tree has changes"
  [ ! -e "$git_dir/MERGE_HEAD" ] || die "merge not committed yet"
  [ ! -d "$git_dir/rebase-apply" ] && [ ! -d "$git_dir/rebase-merge" ] \
    && [ ! -e "$git_dir/CHERRY_PICK_HEAD" ] && [ ! -e "$git_dir/REVERT_HEAD" ] \
    || die "finish the other Git operation first"
}

on_branch() {
  [ "$(git symbolic-ref -q HEAD)" = "refs/heads/$1" ] || die "check out $1 first"
  [ "$(git rev-parse --verify HEAD)" = "$2" ] || die "$1 moved"
}

# One line per merged unit, with every base in ledger order.
ledger_units() {
  git show "${1:-build}:PATCHES.md" | awk -F' \\| ' '
    # Drain the entire file. An early exit can send SIGPIPE to git show.
    /^## / && seen { finished = 1 }
    finished { next }
    /^\| `[^`]+` \| `unit\// {
      seen = 1
      slug = $1; sub(/^\| /, "", slug); gsub(/`/, "", slug)
      bases = ""; rest = $3
      while (match(rest, /`[^`]+`/)) {
        bases = bases " " substr(rest, RSTART + 1, RLENGTH - 2)
        rest = substr(rest, RSTART + RLENGTH)
      }
      if ($5 ~ /not merged/) next
      if (slug !~ /^[[:alnum:]_.-]+$/ || slug in active || $2 != "`unit/" slug "`" || bases == "") {
        print "reassemble: invalid or duplicate row for " slug > "/dev/stderr"
        bad = 1
      }
      n = split(bases, required, " ")
      for (i = 1; i <= n; i++) {
        if (required[i] == "upstream/main") continue
        base = required[i]
        if (!sub(/^unit\//, "", base) || !(base in active)) {
          print "reassemble: ledger lists " slug " before its base " required[i] > "/dev/stderr"
          bad = 1
        }
      }
      active[slug] = 1
      print slug bases
    }
    END { if (bad) exit 1 }'
}

# Choose a commit once. Save both refs, including an absent counterpart,
# so a paused merge cannot silently change the inputs to promotion.
unit_ref() {
  local slug="$1" local_sha="" remote_sha=""
  local_sha="$(git rev-parse -q --verify "refs/heads/unit/$slug")" || [ "$?" = 1 ] || return 1
  remote_sha="$(git rev-parse -q --verify "refs/remotes/origin/unit/$slug")" || [ "$?" = 1 ] || return 1
  printf 'verify refs/heads/unit/%s%s\n' "$slug" "${local_sha:+ $local_sha}" >> "$tmp/refs" || return 1
  printf 'verify refs/remotes/origin/unit/%s%s\n' "$slug" "${remote_sha:+ $remote_sha}" >> "$tmp/refs" || return 1
  if [ -n "$local_sha" ] && [ -n "$remote_sha" ] && [ "$local_sha" != "$remote_sha" ]; then
    if git merge-base --is-ancestor "$remote_sha" "$local_sha"; then
      printf '%s\n' "$local_sha"; return
    fi
    # A rebase onto a newer upstream rewrites every commit. The local branch
    # is that rewrite when each commit subject on origin's copy reappears on
    # it; anything else is work on origin this checkout has not seen.
    local missing common
    common="$(git merge-base "$local_sha" "$remote_sha")" || return 1
    git log --format=%s "$common..$remote_sha" | sort -u > "$tmp/remote" || return 1
    git log --format=%s "$UPSTREAM..$local_sha" | sort -u > "$tmp/local" || return 1
    missing="$(comm -23 "$tmp/remote" "$tmp/local")" || return 1
    if [ -z "$missing" ]; then
      printf 'note: unit/%s rewrites origin/unit/%s; publish it with --force-with-lease\n' \
        "$slug" "$slug" >> "$notes"
      printf '%s\n' "$local_sha"; return
    fi
    die "unit/$slug and origin/unit/$slug have diverged, and origin has commits the local branch lacks: $missing"
  fi
  if [ -n "$local_sha" ]; then printf '%s\n' "$local_sha"
  elif [ -n "$remote_sha" ]; then printf '%s\n' "$remote_sha"
  else die "no branch for unit $slug (neither unit/$slug nor origin/unit/$slug)"
  fi
}

base_ref() {
  case "$1" in
    upstream/main) printf '%s\n' "$UPSTREAM" ;;
    unit/*) unit_ref "${1#unit/}" ;;
    *) die "unrecognised base '$1' in PATCHES.md" ;;
  esac
}

# Freeze the input commits before the first checkout. Replay validates
# only the appended units against their bases. Both modes check row order.
plan_units() {
  local slug bases base tip bref row first second extra behind stale=0
  local count=0 added prior subject
  if [ "$mode" = replay ]; then
    git rev-list --first-parent "$revision" | grep -Fx "$start" >/dev/null \
      || die "the replay point must be on the first-parent history of build"
    ledger_units "$start" > "$tmp/prefix"
    [ -s "$tmp/prefix" ] || die "the earlier ledger has no units"
    count="$(wc -l < "$tmp/prefix")"
    head -n "$((count))" "$tmp/ledger" | cmp -s - "$tmp/prefix" \
      || die "replay needs an unchanged ledger prefix"
    git rev-list --first-parent --reverse --parents --merges "$start..$revision" > "$tmp/history"
  fi
  tail -n "+$((count + 1))" "$tmp/ledger" > "$tmp/suffix"
  [ -s "$tmp/suffix" ] || die "no units to assemble"
  if [ "$mode" = replay ]; then
    added="$(wc -l < "$tmp/suffix")"
    [ "$(wc -l < "$tmp/history")" -ge "$added" ] \
      || die "expected one merge per added unit before any fixups"
    : > "$tmp/fixups"
  else
    : > "$tmp/history"
  fi
  while read -r slug bases; do
    tip="$(unit_ref "$slug")"
    row=-
    if [ "$mode" = replay ]; then
      read -r row first second extra <&3 || die "missing merge for $slug"
      [ -n "$second" ] && [ -z "$extra" ] || die "expected two merge parents for unit/$slug"
      # A merged unit receives fixes as linear fixup commits. Walk back
      # from its pinned tip to the patch that was first merged.
      while [ "$second" != "$tip" ]; do
        IFS=: read -r prior subject <<< "$(git show -s --format='%P:%s' "$tip")"
        case "$prior" in ''|*" "*) die "expected a single parent for a fixup of unit/$slug" ;; esac
        case "$subject" in
          'fixup! '*) printf '%s %s %s\n' "$slug" "$tip" "$prior" >> "$tmp/fixups" ;;
          *) die "the recorded merge differs from unit/$slug" ;;
        esac
        tip="$prior"
      done
    fi
    for base in $bases; do
      bref="$(base_ref "$base")"
      if [ "$mode" = replay ]; then
        git merge-base --is-ancestor "$bref" "$first" || die "missing $base before unit/$slug"
        git merge-base --is-ancestor "$bref" "$tip" || die "unit/$slug is behind $base"
      else
        behind="$(git rev-list --count "$tip..$bref")"
        printf '%-28s %-36s base=%-24s behind_base=%s\n' "$slug" "unit/$slug" "$base" "$behind"
        [ "$behind" = 0 ] || stale=1
      fi
    done
    printf '%s %s %s\n' "$slug" "$tip" "$row" >> "$tmp/units"
  done < "$tmp/suffix" 3< "$tmp/history"
  if [ "$mode" = replay ]; then
    # Every remaining merge must take exactly the next recorded fixup
    # for its unit. No other or missing merge is permitted.
    awk -v added="$added" '
      FILENAME == ARGV[1] {
        unit[$2]=$1; expected[$1]=$2; successor[$3]=$2; pending++; next
      }
      FNR <= added { next }
      NF != 3 || !($3 in unit) || $3 != expected[unit[$3]] { exit 1 }
      { print unit[$3], $3, $1; expected[unit[$3]]=successor[$3]; pending-- }
      END { if (pending) exit 1 }
    ' "$tmp/fixups" "$tmp/history" >> "$tmp/units" || die "unexpected or missing fixup merge"
  fi
  sort -u "$notes"
  [ "$stale" = 0 ] || die "stale units; see CLAUDE.md, When upstream moves"
  sort -u "$tmp/refs" > "$tmp/inputs"
}

verify_inputs() {
  { printf 'verify refs/heads/build %s\n' "$revision"; cat "$tmp/inputs"; } > "$tmp/verify"
  git update-ref --stdin < "$tmp/verify" || die "build or an input branch changed"
}

prepare() {
  local requested ref object
  if [ "$mode" != replay ]; then
    git fetch -q upstream
    git fetch -q origin
  fi
  revision="$(git rev-parse --verify refs/heads/build)"
  ledger_units "$revision" > "$tmp/ledger"
  requested="$UPSTREAM"
  object="$(git rev-parse --verify --quiet --end-of-options "$requested")" \
    || die "cannot resolve $requested; fetch upstream or set REASSEMBLE_BASE to its commit"
  UPSTREAM="$(git rev-parse --verify "$object^{commit}")"
  ref="$(git rev-parse --symbolic-full-name --verify --end-of-options "$requested")"
  if [ -n "$ref" ]; then
    printf 'verify %s %s\n' "$ref" "$object" >> "$tmp/refs"
  fi
  if [ "$mode" = replay ]; then
    start="$(git rev-parse --verify --end-of-options "$1^{commit}")"
    if [ -z "${REASSEMBLE_BASE:-}" ]; then
      UPSTREAM="$(git merge-base "$revision" "$UPSTREAM")"
    fi
    git merge-base --is-ancestor "$UPSTREAM" "$start" || die "base is not in the replay checkpoint"
  else
    start="$UPSTREAM"
  fi
  plan_units
}

# A later merge can mention this unit in its body. Prefer the actual second
# parent and use only the subject as a hint when the unit was rebased.
previous_merge() {
  git log --first-parent --merges --format='%H %P %s' "$revision" |
    awk -v tip="$2" -v name="unit/$1" '
      $3 == tip && !exact {exact=$1}
      tolower($4) == "merge" && !hint {
        label = $5 == "branch" ? $6 : $5
        gsub(/\047|:$/, "", label)
        if (label == name) hint=$1
      }
      END {print exact ? exact : hint}'
}

reuse_resolution() {
  local old="$1" f recorded stage meta side
  [ -n "$old" ] || return 1
  # A file/directory conflict can relocate a file to a synthetic path.
  # Absence at that path on both sides is not evidence for a deletion.
  git ls-files -u -z > "$tmp/stages" || return 1
  while IFS= read -r -d '' stage; do
    meta="${stage%%$'\t'*}"
    f="${stage#*$'\t'}"
    case "${meta##* }" in
      2) side=HEAD ;;
      3) side=MERGE_HEAD ;;
      *) continue ;;
    esac
    recorded="$(git --literal-pathspecs ls-tree --format='%(objectmode) %(objectname)' "$side" -- "$f")" || return 1
    [ "$recorded" = "${meta% *}" ] || return 1
  done < "$tmp/stages"
  : > "$tmp/restore" || return 1
  : > "$tmp/remove" || return 1
  : > "$tmp/gitlinks" || return 1
  while IFS= read -r -d '' f; do
    git --literal-pathspecs diff --quiet --ignore-submodules=none "$old^1" HEAD -- "$f" || return 1
    git --literal-pathspecs diff --quiet --ignore-submodules=none "$old^2" MERGE_HEAD -- "$f" || return 1
    recorded="$(git --literal-pathspecs ls-tree "$old" -- "$f")" || return 1
    if [ -n "$recorded" ]; then
      printf '%s\0' "$f" >> "$tmp/restore" || return 1
    else
      # A deleted submodule loses only its gitlink. The checkout and its
      # ignored files must stay in place.
      recorded="$(git --literal-pathspecs ls-files -u -- "$f")" || return 1
      case "$recorded" in
        160000\ *) printf '%s\0' "$f" >> "$tmp/gitlinks" || return 1 ;;
        *) printf '%s\0' "$f" >> "$tmp/remove" || return 1 ;;
      esac
    fi
  done < "$tmp/conflicts"
  if [ -s "$tmp/restore" ]; then
    git --literal-pathspecs restore --source="$old" --no-recurse-submodules --staged --worktree \
      --pathspec-from-file="$tmp/restore" --pathspec-file-nul || return 1
  fi
  if [ -s "$tmp/remove" ]; then
    git --literal-pathspecs rm -q --pathspec-from-file="$tmp/remove" --pathspec-file-nul || return 1
  fi
  if [ -s "$tmp/gitlinks" ]; then
    git update-index --force-remove -z --stdin < "$tmp/gitlinks" || return 1
  fi
  recorded="$(git ls-files -u)" || return 1
  [ -z "$recorded" ]
}

# Only an actual conflict is resumable. Never infer completion from an
# empty conflict list, since an aborted merge leaves that too.
save_position() {
  printf '%s %s %s %s %s %s %s\n' "$mode" "$TARGET" "$revision" "$UPSTREAM" \
    "$parent" "$tip" "$position" > "$tmp/paused"
  mv "$tmp/paused" "$state/paused"
}

pause_merge() {
  git status --short --untracked-files=no
  if [ ! -d "$state" ]; then
    mkdir "$tmp/pause"
    cp "$tmp/reassemble.sh" "$tmp/inputs" "$tmp/units" "$tmp/pause/"
    mv "$tmp/pause" "$state"
  fi
  save_position
  say "Review staged changes, resolve and commit unit/$slug on $TARGET, then run:"
  printf '  %q continue\n' "$state/reassemble.sh"
  exit 2
}

verify_merge() {
  local head
  head="$(git rev-parse --verify HEAD)"
  on_branch "$TARGET" "$head"
  [ "$(git show -s --format=%P "$head")" = "$parent $tip" ] \
    || die "expected the merge of $tip into $parent on $TARGET"
  if [ -d "$state" ]; then save_position; fi
  parent="$head"
}

merge_next() {
  local slug previous
  tail -n "+$((position + 1))" "$tmp/units" > "$tmp/remaining"
  while read -r slug tip previous <&4; do
    position=$((position + 1))
    on_branch "$TARGET" "$parent"
    require_clean all
    say "merge  $slug  ($tip)"
    guard_update merge "$parent" "$tip"
    if ! git -c submodule.recurse=false merge --no-overwrite-ignore --no-ff -q -m "Merge unit/$slug into build" "$tip"; then
      [ "$(git rev-parse -q --verify MERGE_HEAD)" = "$tip" ] \
        || die "merge of unit/$slug failed before a conflict could be resolved"
      git diff --name-only --ignore-submodules=none -z --diff-filter=U > "$tmp/conflicts"
      [ -s "$tmp/conflicts" ] || die "commit of unit/$slug failed"
      if [ "$previous" = - ]; then previous="$(previous_merge "$slug" "$tip")"; fi
      if ! reuse_resolution "$previous"; then
        say "Conflict merging unit/$slug."
        [ -z "$previous" ] || say "Previous merge: $previous"
        pause_merge
      fi
      git commit -q -m "Merge unit/$slug into build" \
        -m "Reuse $previous because both parents match for every conflicted file." \
        -m "Files: $(tr '\0' ' ' < "$tmp/conflicts")"
      say "       reused the resolution from $previous"
    fi
    verify_merge
  done 4< "$tmp/remaining"
  restore_fork_files
}

# Build the exact fork subset in a private index. The final fast-forward
# checks for local collisions instead of overwriting the user's checkout.
fork_tree() (
  export GIT_INDEX_FILE="$tmp/index"
  git read-tree "$parent"
  git ls-files -z -- "${FORK_FILES[@]}" | git update-index --force-remove -z --stdin
  git ls-tree -rz "$revision" -- "${FORK_FILES[@]}" | git update-index -z --index-info
  git write-tree
)

restore_fork_files() {
  local tree candidate
  on_branch "$TARGET" "$parent"
  require_clean all
  verify_inputs
  fork_tree > "$tmp/tree"
  read -r tree < "$tmp/tree"
  if [ "$mode" = replay ] && [ "$tree" != "$(git rev-parse "$revision^{tree}")" ]; then
    die "replayed tree differs from $revision; $TARGET is not promotable"
  fi
  candidate="$parent"
  if [ "$tree" != "$(git rev-parse "$parent^{tree}")" ]; then
    candidate="$(git commit-tree "$tree" -p "$parent" -m "build: restore the fork-only files")"
    on_branch "$TARGET" "$parent"
    guard_update checkout "$parent" "$candidate"
    git -c submodule.recurse=false merge --no-overwrite-ignore --ff-only -q "$candidate"
  fi
  on_branch "$TARGET" "$candidate"
  require_clean all
  verify_inputs
  { printf '%s %s %s %s\n' "$TARGET" "$revision" "$candidate" "$UPSTREAM"; cat "$tmp/inputs"; } > "$tmp/ready"
  if [ -d "$state" ]; then mv "$state" "$tmp/resumed"; fi
  mv "$tmp/ready" "$ready"
  if [ "$mode" = replay ]; then
    say "identical: $TARGET reproduces the recorded tree of $revision"
  else
    say "$TARGET is assembled. Next: fork/reassemble.sh compare"
  fi
}

cmd_start() {
  require_clean
  case "$TARGET" in
    main|build|unit|unit/*|archive|archive/*|upstream|upstream/*|origin|origin/*) die "reserved target branch $TARGET" ;;
  esac
  [ ! -e "$state" ] || die "a merge is pending; inspect $state before restarting"
  [ "$(git check-ref-format --branch "$TARGET")" = "$TARGET" ] || die "invalid target"
  ! git rev-parse -q --verify "refs/heads/$TARGET" >/dev/null || die "$TARGET exists; inspect it before restarting"
  prepare "$@"
  verify_inputs
  cp "$script" "$tmp/reassemble.sh"
  # A new run cannot inherit a previous run's permission to promote.
  rm -f "$ready"
  guard_update checkout HEAD "$start"
  git switch -q --no-recurse-submodules --no-overwrite-ignore -c "$TARGET" "$start"
  parent="$start"
  position=0
  merge_next
}

cmd_continue() {
  [ -f "$state/paused" ] || die "no paused merge in this worktree"
  read -r mode TARGET revision UPSTREAM parent tip position < "$state/paused"
  [ "${REASSEMBLE_TARGET:-$TARGET}" = "$TARGET" ] || die "pending target is $TARGET"
  require_clean all
  cp "$state/reassemble.sh" "$state/inputs" "$state/units" "$tmp/"
  verify_inputs
  verify_merge
  merge_next
}

cmd_compare() {
  local slug tip candidate completed base build_tree candidate_tree
  if [ -f "$ready" ]; then
    read -r completed _ _ base < "$ready"
    TARGET="${REASSEMBLE_TARGET:-$completed}"
    if [ "$TARGET" = "$completed" ]; then UPSTREAM="$base"; fi
  fi
  candidate="$(git rev-parse -q --verify "refs/heads/$TARGET")" || die "no $TARGET branch"
  build_tree="$(git rev-parse --verify 'refs/heads/build^{tree}')"
  candidate_tree="$(git rev-parse --verify "$candidate^{tree}")"
  if [ "$build_tree" = "$candidate_tree" ]; then
    say "identical: $TARGET has the same tree as build"
  else
    say "$TARGET differs from build in:"
    git diff --stat --ignore-submodules=none refs/heads/build "$candidate" | sed 's/^/  /'
  fi
  say "units in build but not in $TARGET:"
  ledger_units refs/heads/build > "$tmp/ledger"
  while read -r slug _; do
    tip="$(unit_ref "$slug")"
    git merge-base --is-ancestor "$tip" "$candidate" || {
      [ "$?" = 1 ] || die "cannot check ancestry of $slug"
      say "  MISSING $slug"
    }
  done < "$tmp/ledger"
}

cmd_promote() {
  local candidate origin
  [ ! -e "$state" ] && [ -s "$ready" ] || die "no completed assembly in this worktree"
  read -r TARGET revision candidate _ < "$ready"
  [ "${REASSEMBLE_TARGET:-$TARGET}" = "$TARGET" ] || die "completed target is $TARGET"
  require_clean
  on_branch build "$revision"

  guard_update promote "$revision" "$candidate" "$ready" "$TARGET"
  rm "$ready"
  say "build moved from $revision to $candidate"
  if origin="$(git rev-parse -q --verify refs/remotes/origin/build)"; then
    say "Publish with: git push --force-with-lease=build:$origin origin build"
  fi
}

# Git 2.50.1 can overwrite ignored paths even with merge --no-overwrite-ignore.
# Check what Git would actually write, including paths relocated during a merge.
guard_update() {
  python3 -I - "$@" <<'PYTHON'
import os
import subprocess
import sys
from pathlib import Path


def protect_untracked(old, new):
    added = subprocess.check_output([
        "git", "diff", "--ignore-submodules=none", "--name-only", "--diff-filter=AT",
        "--no-renames", "-z", old, new, "--",
    ])
    for name in added.split(b"\0")[:-1]:
        path = Path(os.fsdecode(name))
        # ls-files does not descend into a nested repository. Do not write
        # through its root, even when the parent project ignores it.
        for parent in reversed(path.parents):
            if parent == Path("."):
                continue
            if parent.is_symlink() or (parent.exists() and not parent.is_dir()):
                path = parent
                break
            if os.path.lexists(parent / ".git"):
                sys.exit(f"reassemble: path inside another repository: {path}")
        if not os.path.lexists(path):
            continue
        if not path.is_symlink() and path.is_dir():
            # A gitlink records a commit without updating the directory.
            if subprocess.check_output([
                "git", "--literal-pathspecs", "ls-tree", new, "--", path,
            ]).startswith(b"160000 "):
                continue
            if os.path.lexists(path / ".git"):
                sys.exit(f"reassemble: another repository occupies {path}")
        if subprocess.check_output([
            "git", "--literal-pathspecs", "ls-files", "--others", "--directory",
            "--no-empty-directory", "-z", "--", path,
        ]):
            sys.exit(f"reassemble: local path would be overwritten: {path}")


def check_owner(target):
    head = subprocess.run(["git", "symbolic-ref", "-q", "HEAD"], stdout=subprocess.PIPE)
    if head.returncode or head.stdout.strip() != b"refs/heads/build":
        sys.exit("reassemble: build is no longer checked out")
    wanted = os.fsencode("refs/heads/" + target)
    listing = subprocess.check_output(["git", "worktree", "list", "--porcelain", "-z"])
    if b"branch " + wanted in listing.split(b"\0"):
        sys.exit(f"reassemble: {target} is checked out")
    # A rebase detaches HEAD while retaining ownership of its branch.
    common = Path(os.fsdecode(subprocess.check_output(["git", "rev-parse", "--git-common-dir"]).strip()))
    for directory in [common, *(common / "worktrees").glob("*")]:
        for name in ["rebase-merge/head-name", "rebase-apply/head-name", "BISECT_START"]:
            try:
                owner = (directory / name).read_bytes().strip()
            except (FileNotFoundError, NotADirectoryError):
                continue
            if owner in (wanted, os.fsencode(target)):
                sys.exit(f"reassemble: {target} is in use by another worktree")


action, old, new = sys.argv[1:4]
if action == "merge":
    result = subprocess.run(
        ["git", "merge-tree", "--write-tree", "--no-messages", "HEAD", new],
        stdout=subprocess.PIPE,
    )
    # Exit 1 includes a real tree with unresolved conflicts.
    if result.returncode not in (0, 1) or not result.stdout:
        sys.exit("reassemble: cannot determine incoming merge paths")
    new = result.stdout.split(b"\n", 1)[0].decode("ascii")
if action in ("merge", "checkout"):
    protect_untracked(old, new)
    sys.exit(0)

path, target = sys.argv[4:]
with open(path) as receipt:
    branch, initial, candidate, _ = receipt.readline().split()
    checks = receipt.read()
if action != "promote" or (branch, initial, candidate) != (target, old, new):
    sys.exit("reassemble: a different assembly has completed")

# Keep the refs locked through the checkout update. Closing the input
# without a commit aborts the transaction on any refusal.
with subprocess.Popen(["git", "update-ref", "-m", "promote verified assembly", "--stdin"],
                      text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as refs:
    def send(command):
        refs.stdin.write(command + "\n")
        refs.stdin.flush()
        if refs.stdout.readline() != command + ": ok\n":
            sys.exit("reassemble: promotion refused, check the recorded refs")

    send("start")
    refs.stdin.write(checks)
    refs.stdin.write(f"update refs/heads/build {new} {old}\n")
    refs.stdin.write(f"delete refs/heads/{target} {new}\n")
    send("prepare")
    check_owner(target)
    if subprocess.check_output(["git", "status", "--porcelain", "--untracked-files=no", "--ignore-submodules=none"]):
        sys.exit("reassemble: checkout changed during promotion")
    protect_untracked(old, new)
    if subprocess.call(["git", "read-tree", "--no-recurse-submodules", "-m", "-u", old, new]):
        sys.exit("reassemble: cannot update checkout, build unchanged")
    send("commit")
PYTHON
}

mode="${1:-}"
case "$mode" in
  check) prepare ;;
  start) cmd_start ;;
  replay) [ "$#" -eq 2 ] || die "usage: fork/reassemble.sh replay REV"; cmd_start "$2" ;;
  continue) cmd_continue ;;
  compare) cmd_compare ;;
  promote) cmd_promote ;;
  *) sed -n '2,9p' "$0"; exit 64 ;;
esac
