#!/bin/sh
# Counts how many times a rebase onto upstream stops, and on what.
#
# This is a MEASUREMENT, not an integration. Conflicts are resolved
# mechanically by taking drover's side wholesale, which produces a tree that
# must never be kept -- upstream's changes to those files are discarded. The
# branch it runs on is expected to be thrown away.
#
# It exists because the seam is justified by a number nobody had measured. The
# plan asserted ~69 conflict stops from a hunk count; this runs the rebase and
# counts.
#
# Usage: scripts/rebase_stop_count.sh <scratch-branch> [upstream-ref]

set -eu

BRANCH="$1"
UPSTREAM="${2:-origin/master}"
LOG="${REBASE_STOP_LOG:-/tmp/rebase-stops.txt}"

git checkout -q "$BRANCH"
: > "$LOG"

# rerere records each resolution so a second run can show what it replays.
git config rerere.enabled true

stops=0
if git rebase "$UPSTREAM" >/dev/null 2>&1; then
    echo "rebase completed with no conflicts"
    echo "stops: 0"
    exit 0
fi

while [ -d "$(git rev-parse --git-path rebase-merge)" ] \
   || [ -d "$(git rev-parse --git-path rebase-apply)" ]; do
    stops=$((stops + 1))

    subject=$(git log --format=%s -1 REBASE_HEAD 2>/dev/null || echo '<unknown>')
    files=$(git diff --name-only --diff-filter=U | tr '\n' ' ')
    printf '%03d\t%s\t%s\n' "$stops" "$files" "$subject" >> "$LOG"

    # Take drover's side for every unmerged path. In a rebase "theirs" is the
    # commit being replayed, i.e. ours.
    git diff --name-only --diff-filter=U | while IFS= read -r f; do
        git checkout --theirs -- "$f" 2>/dev/null || git rm -qf "$f" 2>/dev/null || true
        git add -- "$f" 2>/dev/null || true
    done

    if ! GIT_EDITOR=true git rebase --continue >/dev/null 2>&1; then
        # Either another conflict (loop continues) or an empty commit.
        if git diff --name-only --diff-filter=U | grep -q .; then
            continue
        fi
        GIT_EDITOR=true git rebase --skip >/dev/null 2>&1 || true
    fi

    if [ "$stops" -gt 400 ]; then
        echo "aborting: more than 400 stops, something is wrong" >&2
        git rebase --abort || true
        exit 1
    fi
done

echo "stops: $stops"
echo "log:   $LOG"
