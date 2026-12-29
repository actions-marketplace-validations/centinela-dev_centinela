#!/usr/bin/env bash
# Packs one binary with LICENSE and NOTICE. The same files always give the same bytes, so digests
# pinned in the Action before a tag still match the archives built from it.
set -euo pipefail

if [ "$#" -ne 2 ]; then
  echo "usage: package-release.sh <binary> <archive.tar.gz|archive.zip>" >&2
  exit 2
fi
binary="$1"
archive="$2"
if [ ! -s "$binary" ]; then
  echo "package-release: $binary is missing or empty" >&2
  exit 1
fi

export TZ=UTC LC_ALL=C
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
name="$(basename "$binary")"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT

cp "$binary" "$stage/$name"
cp "$root/LICENSE" "$root/NOTICE" "$stage/"
chmod 755 "$stage/$name"
chmod 644 "$stage/LICENSE" "$stage/NOTICE"
touch -t 198001010000 "$stage"/*

rm -f "$archive"
case "$archive" in
  *.tar.gz)
    tar --format=ustar --owner=0 --group=0 --numeric-owner -C "$stage" -cf - "$name" LICENSE NOTICE |
      gzip -9n > "$archive"
    ;;
  *.zip)
    (cd "$stage" && zip -X -q - "$name" LICENSE NOTICE) > "$archive"
    ;;
  *)
    echo "package-release: unsupported archive type: $archive" >&2
    exit 2
    ;;
esac
