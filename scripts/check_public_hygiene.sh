#!/usr/bin/env bash
set -euo pipefail

# Verify public repository hygiene:
# 1. Fail loudly if not inside a git work tree or if any git check fails.
# 2. Reject private planning directories (.docs, .doc, .issues) at any path depth
#    across tracked files, staged paths, and untracked non-ignored files.
# 3. Scan staged index blobs, tracked working-tree files, and untracked non-ignored
#    files for private planning paths or internal decision note references.

repo_root="$(git rev-parse --show-toplevel)"
cd "$repo_root"
git rev-parse --is-inside-work-tree >/dev/null

PAT_PRIVATE_PATH='(^|/)\.(docs|doc|issues)(/|$)'
PAT_PRIVATE_TEXT='(^|[^[:alnum:]_])\.(docs|doc|issues)(/|[^[:alnum:]_]|$)'
PAT_DECISIONS='owner''-decisions'

status=0

tmp_tracked="$(mktemp)"
tmp_staged="$(mktemp)"
tmp_untracked="$(mktemp)"
trap 'rm -f "$tmp_tracked" "$tmp_staged" "$tmp_untracked"' EXIT

git ls-files -z > "$tmp_tracked"
git diff --cached --diff-filter=d --name-only -z > "$tmp_staged"
git ls-files -z --others --exclude-standard > "$tmp_untracked"

check_paths() {
    local label="$1"
    local list_file="$2"
    while IFS= read -r -d '' path; do
        if printf '%s\n' "$path" | grep -Eq "$PAT_PRIVATE_PATH"; then
            echo "ERROR: $label path lives under private planning directory: $path" >&2
            status=1
        fi
    done < "$list_file"
}

scan_worktree_list() {
    local label="$1"
    local list_file="$2"
    while IFS= read -r -d '' file; do
        case "$file" in
            .gitignore|rules/global_rules.md|scripts/check_public_hygiene.sh)
                continue
                ;;
        esac
        if [ ! -f "$file" ]; then
            continue
        fi
        set +e
        grep -nIE "${PAT_PRIVATE_TEXT}|${PAT_DECISIONS}" "./$file" >/dev/null 2>&1
        rc=$?
        set -e
        if [ "$rc" -eq 0 ]; then
            echo "ERROR: private reference detected in $label file $file:" >&2
            grep -nIE "${PAT_PRIVATE_TEXT}|${PAT_DECISIONS}" "./$file" >&2
            status=1
        elif [ "$rc" -gt 1 ]; then
            echo "ERROR: grep failed scanning $label file $file (exit $rc)" >&2
            exit "$rc"
        fi
    done < "$list_file"
}

check_paths "tracked" "$tmp_tracked"
check_paths "staged" "$tmp_staged"
check_paths "untracked" "$tmp_untracked"

# Scan staged index blobs (git grep returns 0 on match, 1 on no match, >1 on error).
set +e
staged_hits="$(git grep --cached -nIE -e "${PAT_PRIVATE_TEXT}|${PAT_DECISIONS}" -- \
    ':(exclude).gitignore' ':(exclude)rules/global_rules.md' ':(exclude)scripts/check_public_hygiene.sh' 2>&1)"
rc=$?
set -e
if [ "$rc" -eq 0 ]; then
    echo "ERROR: private reference detected in staged index content:" >&2
    printf '%s\n' "$staged_hits" >&2
    status=1
elif [ "$rc" -gt 1 ]; then
    echo "ERROR: git grep --cached failed (exit $rc): $staged_hits" >&2
    exit "$rc"
fi

scan_worktree_list "tracked" "$tmp_tracked"
scan_worktree_list "untracked" "$tmp_untracked"

if [ "$status" -ne 0 ]; then
    echo "Public hygiene check FAILED." >&2
    exit 1
fi

echo "Public hygiene check OK."
