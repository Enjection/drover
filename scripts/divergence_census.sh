#!/bin/sh
# Measures drover's divergence from upstream herdr.
#
# Every figure in .omc/plans/drover-seam.md comes from this script. It exists
# because revision 1 of that plan quoted numbers that were retyped rather than
# run: it reported 156 hunks across 9 files when the real surface was 524 across
# 83, having measured a single trial merge's conflict set and called it the
# divergence.
#
# Hunk counts are only meaningful at a pinned context width -- the same diff is
# 49 hunks at -U0 and 1 at -U200 -- so CONTEXT is fixed here and must not be
# passed in.
#
# Usage: scripts/divergence_census.sh [upstream-ref]   (default: origin/master)

set -eu

UPSTREAM="${1:-origin/master}"
CONTEXT=3

BASE=$(git merge-base HEAD "$UPSTREAM")
echo "base:     $(git log --oneline -1 "$BASE")"
echo "upstream: $(git log --oneline -1 "$UPSTREAM")"
echo "head:     $(git log --oneline -1 HEAD)"
echo

# A file is upstream-owned if it existed at the merge base. Everything else we
# created, and upstream has never touched a file we created.
owned=$(mktemp)
created=$(mktemp)
trap 'rm -f "$owned" "$created"' EXIT

git diff --name-only "$BASE"..HEAD -- 'src/*' | while IFS= read -r f; do
    if git cat-file -e "$BASE:$f" 2>/dev/null; then
        echo "$f" >> "$owned"
    else
        echo "$f" >> "$created"
    fi
done

owned_n=$(wc -l < "$owned" | tr -d ' ')
created_n=$(wc -l < "$created" | tr -d ' ')
hunks=$(git diff "-U$CONTEXT" "$BASE"..HEAD -- $(tr '\n' ' ' < "$owned") | grep -c '^@@' || true)

echo "== surface (context -U$CONTEXT) =="
echo "  upstream-owned files modified: $owned_n"
echo "  files we created:              $created_n"
echo "  hunks in upstream-owned files: $hunks"
echo

echo "== per file: hunks x upstream commits since base =="
printf '  %-40s %6s %6s %7s\n' FILE HUNKS UPSTRM SCORE
while IFS= read -r f; do
    h=$(git diff "-U$CONTEXT" "$BASE"..HEAD -- "$f" | grep -c '^@@' || true)
    u=$(git log --oneline "$BASE".."$UPSTREAM" -- "$f" | wc -l | tr -d ' ')
    printf '  %-40s %6s %6s %7s\n' "$f" "$h" "$u" "$((h * u))"
done < "$owned" | sort -k4 -nr | head -15
echo

# Class A commits touch a file that existed at the base, so they can conflict on
# every rebase. Class B commits touch only files we created, so they never can.
a=0
b=0
for c in $(git rev-list "$BASE"..HEAD); do
    touches_upstream=no
    for f in $(git show --name-only --format= "$c"); do
        if git cat-file -e "$BASE:$f" 2>/dev/null; then
            touches_upstream=yes
            break
        fi
    done
    if [ "$touches_upstream" = yes ]; then a=$((a + 1)); else b=$((b + 1)); fi
done

echo "== series =="
echo "  Class A (can conflict): $a"
echo "  Class B (cannot):       $b"
echo "  total:                  $((a + b))"
