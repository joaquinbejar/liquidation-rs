#!/usr/bin/env bash
set -euo pipefail

# Verify public repository hygiene:
# 1. No private planning directories or internal decision notes tracked in git.
# 2. No accidental references to private planning paths in tracked public files.
# 3. No stale private references inside crate tarballs (verified cleanly via git ls-files).

PAT_PRIVATE_DIR='\.''docs/'
PAT_DECISIONS='owner''-decisions'

status=0

# Ensure no tracked files live inside private directories.
if git ls-files | grep -E "^${PAT_PRIVATE_DIR}|/${PAT_PRIVATE_DIR}" >/dev/null 2>&1; then
    echo "ERROR: tracked files found under private planning directory:" >&2
    git ls-files | grep -E "^${PAT_PRIVATE_DIR}|/${PAT_PRIVATE_DIR}" >&2
    status=1
fi

# Scan tracked files for forbidden private directory references.
while IFS= read -r -d '' file; do
    case "$file" in
        .gitignore|rules/global_rules.md|scripts/check_public_hygiene.sh)
            continue
            ;;
    esac
    if [ ! -f "$file" ]; then
        continue
    fi
    if grep -nE "${PAT_PRIVATE_DIR}|${PAT_DECISIONS}" "$file" >/dev/null 2>&1; then
        echo "ERROR: private reference detected in tracked file $file:" >&2
        grep -nE "${PAT_PRIVATE_DIR}|${PAT_DECISIONS}" "$file" >&2
        status=1
    fi
done < <(git ls-files -z)

# Also scan untracked non-ignored files in working tree so new files are checked before git add.
while IFS= read -r -d '' file; do
    case "$file" in
        .gitignore|rules/global_rules.md|scripts/check_public_hygiene.sh)
            continue
            ;;
    esac
    if [ ! -f "$file" ]; then
        continue
    fi
    if grep -nE "${PAT_PRIVATE_DIR}|${PAT_DECISIONS}" "$file" >/dev/null 2>&1; then
        echo "ERROR: private reference detected in untracked file $file:" >&2
        grep -nE "${PAT_PRIVATE_DIR}|${PAT_DECISIONS}" "$file" >&2
        status=1
    fi
done < <(git ls-files -z --others --exclude-standard)

if [ "$status" -ne 0 ]; then
    echo "Public hygiene check FAILED." >&2
    exit 1
fi

echo "Public hygiene check OK."
