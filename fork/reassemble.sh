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
# Nothing here touches `build` except `promote`, so a rebuild can be tried,
# thrown away (`git branch -D build-next`) and tried again.
#
# REASSEMBLE_BASE=<commit> builds on that commit instead of upstream/main, and
# `check` compares every unit against it: for changing one unit after upstream
# has moved, without taking the new upstream. Every unit based on upstream/main
# must already contain that commit.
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
# Bash 3.2 compatible: this runs under /bin/bash on macOS.
set -euo pipefail

FORK_FILES="AGENTS.md CLAUDE.md PATCHES.md BACKLOG.md fork"
TARGET="${REASSEMBLE_TARGET:-build-next}"
UPSTREAM="${REASSEMBLE_BASE:-upstream/main}"

top="$(git rev-parse --show-toplevel)"
cd "$top"
state="$(cd "$(git rev-parse --git-dir)" && pwd)/reassemble"
# Notes from unit_ref, which runs in command substitutions; printed once.
notes="$(mktemp)"
trap 'rm -f "$notes"' EXIT

die() { printf 'reassemble: %s\n' "$*" >&2; exit 1; }
say() { printf '%s\n' "$*"; }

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
      print slug bases
    }'
}

# The commit a unit points at. A local branch and origin's copy must agree
# when both exist, so a stale local branch cannot be merged by accident.
unit_ref() {
  local slug="$1" local_sha="" remote_sha=""
  local_sha="$(git rev-parse -q --verify "refs/heads/unit/$slug" || true)"
  remote_sha="$(git rev-parse -q --verify "refs/remotes/origin/unit/$slug" || true)"
  if [ -n "$local_sha" ] && [ -n "$remote_sha" ] && [ "$local_sha" != "$remote_sha" ]; then
    if git merge-base --is-ancestor "$remote_sha" "$local_sha"; then
      printf '%s\n' "unit/$slug"; return
    fi
    # A rebase onto a newer upstream rewrites every commit. The local branch
    # is that rewrite when each commit subject on origin's copy reappears on
    # it; anything else is work on origin this checkout has not seen.
    local missing
    missing="$(comm -23 \
      <(git log --format=%s "$(git merge-base "$local_sha" "$remote_sha")..$remote_sha" | sort -u) \
      <(git log --format=%s "$UPSTREAM..$local_sha" | sort -u))"
    if [ -z "$missing" ]; then
      printf 'note: unit/%s rewrites origin/unit/%s; publish it with --force-with-lease\n' \
        "$slug" "$slug" >> "$notes"
      printf '%s\n' "unit/$slug"; return
    fi
    die "unit/$slug and origin/unit/$slug have diverged, and origin has commits the local branch lacks: $missing"
  fi
  if [ -n "$local_sha" ]; then printf '%s\n' "unit/$slug"
  elif [ -n "$remote_sha" ]; then printf '%s\n' "origin/unit/$slug"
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

cmd_check() {
  git fetch -q upstream && git fetch -q origin
  local stale=0 slug bases base ref bref behind merged=""
  while read -r slug bases; do
    ref="$(unit_ref "$slug")"
    [ -n "$bases" ] || die "no base for $slug in PATCHES.md"
    for base in $bases; do
      case " $merged " in *" ${base#unit/} "*) ;; *)
        [ "$base" = "upstream/main" ] || die "ledger lists $slug before its base $base" ;;
      esac
      bref="$(base_ref "$base")"
      behind="$(git rev-list --count "$ref..$bref")"
      printf '%-28s %-36s base=%-24s behind_base=%s\n' "$slug" "$ref" "$base" "$behind"
      [ "$behind" = 0 ] || stale=1
    done
    merged="$merged $slug"
  done < <(ledger_units)
  sort -u "$notes"
  if [ "$stale" = 1 ]; then
    say ""
    say "Some units do not contain their base. Rebase them first (CLAUDE.md, 'When upstream moves'):"
    say "  a unit on upstream/main:   git rebase upstream/main unit/<slug>"
    say "  a stack:                   git rebase --update-refs upstream/main unit/<leaf>"
    say "  a unit on several units:   merge its current bases and reapply its own commit (CLAUDE.md, 'A unit that needs several units')"
    return 1
  fi
}

merge_next() {
  local slug ref old
  while [ -s "$state/todo" ]; do
    read -r slug old < "$state/todo"
    if [ -n "$old" ]; then
      ref="$(git rev-parse "$old^2")"
    else
      ref="$(unit_ref "$slug")"
    fi
    say "merge  $slug  ($ref)"
    if ! git merge --no-ff -q -m "Merge unit/$slug into build" "$ref"; then
      if [ -z "$old" ]; then
        old="$(git log --format=%H --merges --first-parent "$(cat "$state/old")" \
               --grep="unit/$slug" | head -n 1)"
      fi
      if [ -n "$old" ] && reuse_resolution "$old"; then
        git commit -q -F - <<MSG
Merge unit/$slug into build

Every conflicted file had, on both sides, the same content as in the
previous build's merge of this unit ($old), so that resolution is reused
unchanged. Files: $(tr '\n' ' ' < "$state/reused")
MSG
        say "       reused the resolution from $old"
      else
        say ""
        say "Conflict merging unit/$slug. Files:"
        git diff --name-only --diff-filter=U | sed 's/^/  /'
        [ -z "$old" ] || say "The old build merged it in $old; 'git show $old:<file>' is a hint only."
        say "Resolve, 'git commit' (name the conflicting unit in the message), then:"
        say "  $state/reassemble.sh continue"
        exit 2
      fi
    fi
    sed -i '' 1d "$state/todo"
  done
  restore_fork_files
}

# Take the old merge's result for each conflicted file, but only when both
# sides of that file are byte-identical to the old merge's two parents.
# Resolves nothing and returns 1 if any file fails that test.
reuse_resolution() {
  local old="$1" f
  local files; files="$(git diff --name-only --diff-filter=U)"
  [ -n "$files" ] || return 1
  while IFS= read -r f; do
    [ "$(git rev-parse -q --verify "HEAD:$f")" = "$(git rev-parse -q --verify "$old^1:$f")" ] || return 1
    [ "$(git rev-parse -q --verify "MERGE_HEAD:$f")" = "$(git rev-parse -q --verify "$old^2:$f")" ] || return 1
  done <<< "$files"
  while IFS= read -r f; do
    git checkout "$old" -- "$f"
  done <<< "$files"
  printf '%s\n' "$files" > "$state/reused"
}

restore_fork_files() {
  local old; old="$(cat "$state/old")"
  # shellcheck disable=SC2086 # FORK_FILES is a word list on purpose
  git checkout "$old" -- $FORK_FILES
  if ! git diff --quiet --cached; then
    git commit -q -m "build: restore the fork-only files"
  fi
  if [ -f "$state/replay" ]; then
    rm -rf "$state"
    [ "$(git rev-parse "$old^{tree}")" = "$(git rev-parse "HEAD^{tree}")" ] \
      || die "replayed tree differs from $old"
    say "identical: $TARGET reproduces the recorded tree of $old"
    return
  fi
  rm -rf "$state"
  say ""
  say "$TARGET is assembled. Next: fork/reassemble.sh compare"
}

# Reproduce an already integrated suffix without rebuilding earlier releases.
# A moved unit or base needs a full assembly. Record each exact merge so
# conflict resolution cannot select a later message mentioning the same unit.
replay_units() {
  local anchor=$1 revision=$2 prior all todo history slug bases base ref bref old parent tip extra
  git rev-list --first-parent "$revision" | grep -Fx "$anchor" >/dev/null \
    || die "the replay point must be on the first-parent history of build"
  prior="$(ledger_units "$anchor")" || die "cannot read the earlier ledger"
  all="$(ledger_units "$revision")" || die "cannot read the current ledger"
  [ -n "$prior" ] || die "the earlier ledger has no units"
  case "$all" in
    "$prior"$'\n'*) todo="${all#"$prior"$'\n'}" ;;
    *) die "replay needs an unchanged ledger prefix followed by new units" ;;
  esac
  history="$(git rev-list --first-parent --reverse --parents --merges "$anchor..$revision")" \
    || die "cannot read the merge history"
  [ "$(wc -l <<<"$history")" -eq "$(wc -l <<<"$todo")" ] || die "expected one merge per added unit"
  while read -r slug bases; do
    read -r old parent tip extra <&3 || die "missing merge for $slug"
    [ -z "$extra" ] && [ -n "$bases" ] || die "invalid merge or base for $slug"
    ref="$(unit_ref "$slug")" || return 1
    [ "$tip" = "$(git rev-parse "$ref")" ] || die "the recorded merge differs from unit/$slug"
    for base in $bases; do
      bref="$(base_ref "$base")" || return 1
      git merge-base --is-ancestor "$bref" "$parent" || die "missing $base before unit/$slug"
      git merge-base --is-ancestor "$bref" "$tip" || die "unit/$slug is behind $base"
    done
    printf '%s %s\n' "$slug" "$old"
  done <<<"$todo" 3<<<"$history"
}

cmd_start() {
  local start="$UPSTREAM" todo revision
  [ -z "$(git status --porcelain --untracked-files=no)" ] || die "working tree has changes"
  [ ! -d "$state" ] || die "a rebuild is in progress; 'continue' it or 'rm -rf $state'"
  ! git rev-parse -q --verify "refs/heads/$TARGET" >/dev/null \
    || die "$TARGET exists; delete it (git branch -D $TARGET) to start over"
  if [ "$#" -eq 1 ]; then
    start="$(git rev-parse --verify --end-of-options "$1^{commit}")"
    revision="$(git rev-parse build)"
    UPSTREAM="$(git merge-base "$revision" upstream/main)"
    todo="$(replay_units "$start" "$revision")" || die "cannot replay this range"
  else
    cmd_check || die "stale units; see above"
    revision="$(git rev-parse build)"
  fi
  mkdir -p "$state"
  cp "$0" "$state/reassemble.sh"
  printf '%s\n' "$revision" > "$state/old"
  if [ "$#" -eq 1 ]; then
    touch "$state/replay"
    printf '%s\n' "$todo" > "$state/todo"
  else
    ledger_units "$revision" | awk '{print $1}' > "$state/todo"
  fi
  git switch -q -c "$TARGET" "$start"
  merge_next
}

cmd_continue() {
  [ -d "$state" ] || die "no rebuild in progress"
  [ -z "$(git diff --name-only --diff-filter=U)" ] || die "unresolved files remain"
  git rev-parse -q --verify MERGE_HEAD >/dev/null && die "merge not committed yet; run 'git commit'"
  sed -i '' 1d "$state/todo"
  merge_next
}

cmd_compare() {
  git rev-parse -q --verify "refs/heads/$TARGET" >/dev/null || die "no $TARGET branch"
  local files
  files="$(git diff --name-only build "$TARGET")"
  if [ -z "$files" ]; then
    say "identical: $TARGET has the same tree as build"
  else
    say "$TARGET differs from build in:"
    git diff --stat build "$TARGET" | sed 's/^/  /'
  fi
  say "units in build but not in $TARGET:"
  local slug base
  while read -r slug base; do
    git merge-base --is-ancestor "$(unit_ref "$slug")" "$TARGET" || say "  MISSING $slug"
  done < <(ledger_units)
}

cmd_promote() {
  [ "$(git branch --show-current)" = build ] || die "check out build first"
  [ -z "$(git status --porcelain --untracked-files=no)" ] || die "working tree has changes"
  git rev-parse -q --verify "refs/heads/$TARGET" >/dev/null || die "no $TARGET branch"
  local old; old="$(git rev-parse build)"
  git reset -q --hard "$TARGET"
  git branch -D -q "$TARGET"
  say "build moved from $old to $(git rev-parse --short HEAD); the old tip stays in the reflog."
  say "Publish with: git push --force-with-lease=build:$(git rev-parse origin/build) origin build"
}

case "${1:-}" in
  check) cmd_check ;;
  start) cmd_start ;;
  replay) [ "$#" -eq 2 ] || die "usage: fork/reassemble.sh replay REV"; cmd_start "$2" ;;
  continue) cmd_continue ;;
  compare) cmd_compare ;;
  promote) cmd_promote ;;
  *) sed -n '2,9p' "$0"; exit 64 ;;
esac
