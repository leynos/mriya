#!/usr/bin/env bash
# Print an unambiguous manifest of every entry below a directory.
#
# Regular files are recorded by sha256sum, which escapes unusual names. Every
# other entry is recorded as a NUL-delimited type, path and, for a symlink,
# its target, so no path or target content can be confused with a separator.
#
# Usage: cache-manifest.sh <directory>
set -euo pipefail

# Pin collation so two guests with different locales order identical entries
# identically; the manifests are compared byte for byte.
export LC_ALL=C

directory=${1:?usage: cache-manifest.sh <directory>}
cd "$directory"

if [ -z "$(find . -mindepth 1 -print -quit)" ]; then
  echo "the directory is empty; refusing to write an empty manifest" >&2
  exit 1
fi

{ find . -type f -print0 | sort -z | xargs -0 -r sha256sum ; printf '\0' ; \
  find . -mindepth 1 ! -type f -print0 | sort -z | \
  while IFS= read -r -d '' entry; do
    kind=$(find "$entry" -maxdepth 0 -printf '%y')
    if [ "$kind" = l ]; then
      printf 'l\0%s\0' "$entry"
      readlink "$entry"
      printf '\0'
    else
      printf '%s\0%s\0' "$kind" "$entry"
    fi
  done ; }