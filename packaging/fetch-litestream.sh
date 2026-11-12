#!/usr/bin/env bash
# Puts Litestream, at packaging/litestream.version, into an image build context
# for the Dockerfile's hub stage: CONTEXT/hub/litestream/<arch>/litestream for
# each Docker architecture given (default amd64 arm64), each checked against
# the release's checksums. Also makes CONTEXT/hub/empty, the directory the hub
# stage makes its writable directories from.
#
#   packaging/fetch-litestream.sh CONTEXT [ARCH...]
set -euo pipefail

context=${1:?usage: fetch-litestream.sh CONTEXT [ARCH...]}
shift
arches=("$@")
[ ${#arches[@]} -gt 0 ] || arches=(amd64 arm64)

here=$(cd "$(dirname "$0")" && pwd)
version=$(tr -d '[:space:]' < "$here/litestream.version")
base="https://github.com/benbjohnson/litestream/releases/download/v$version"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

curl -fsSL -o "$work/checksums.txt" "$base/checksums.txt"
for arch in "${arches[@]}"; do
  case "$arch" in
    amd64) release=x86_64 ;;
    arm64) release=arm64 ;;
    *) echo "Litestream has no linux release for $arch" >&2; exit 1 ;;
  esac
  file="litestream-$version-linux-$release.tar.gz"
  curl -fsSL -o "$work/$file" "$base/$file"
  want=$(awk -v f="$file" '$2 == f { print $1 }' "$work/checksums.txt")
  [ -n "$want" ] || { echo "$file is not in the release's checksums" >&2; exit 1; }
  got=$(sha256sum "$work/$file" | awk '{ print $1 }')
  [ "$got" = "$want" ] || { echo "$file has sha256 $got, and the release says $want" >&2; exit 1; }
  dest="$context/hub/litestream/$arch"
  mkdir -p "$dest"
  tar -xzf "$work/$file" -C "$dest" litestream
  echo "$arch: Litestream $version"
done
mkdir -p "$context/hub/empty"
touch "$context/hub/empty/.keep"
