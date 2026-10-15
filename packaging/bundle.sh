#!/usr/bin/env bash
# Assembles a built checkout into the Taggart package: a directory to point
# TAGGART_HOME and `--root` at, wherever it is unpacked. Checks that it boots
# and extracts from there, then packs it.
#
#   packaging/bundle.sh [OUT]        default target/package
#
# Run after `cargo xtask build-laws` and the release build. Writes
# OUT/taggart/ and OUT/taggart-<version>-<os>-<arch>.tar.gz with its .sha256.
# PACKAGE_VERSION names the version (default: the commit).
set -euo pipefail

cd "$(dirname "$0")/.."
OUT=${1:-target/package}
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)

VERSION=${PACKAGE_VERSION:-$(git rev-parse --short=12 HEAD 2>/dev/null || echo unknown)}
OS=$(uname -s | tr '[:upper:]' '[:lower:]')
case $(uname -m) in
  x86_64 | amd64) ARCH=amd64 ;;
  aarch64 | arm64) ARCH=arm64 ;;
  *) ARCH=$(uname -m) ;;
esac
NAME=taggart-$VERSION-$OS-$ARCH
PKG=$OUT/taggart

BINS=(taggart taggartd taggart-mcp taggart-ls)
for b in "${BINS[@]}"; do
  [ -x "target/release/$b" ] || { echo "target/release/$b is missing: build in release first" >&2; exit 1; }
done
for d in laws registry sources embed-model; do
  [ -d "target/$d" ] || { echo "target/$d is missing: run cargo xtask build-laws first" >&2; exit 1; }
done

rm -rf "$PKG"
mkdir -p "$PKG/target/release"
for b in "${BINS[@]}"; do
  cp "target/release/$b" "$PKG/target/release/"
done
if command -v strip >/dev/null && [ "$OS" = linux ]; then
  for b in "${BINS[@]}"; do
    strip "$PKG/target/release/$b"
  done
fi
cp -R target/laws target/registry target/sources target/embed-model "$PKG/target/"

# The kernel and dialect texts, at the paths `:install` is given in a checkout.
find crates -name '*.tg' -not -path '*/corpus/*' -not -path '*/tests/*' -not -path '*/examples/*' | while read -r f; do
  mkdir -p "$PKG/$(dirname "$f")"
  cp "$f" "$PKG/$f"
done

COMMIT=$(git rev-parse HEAD 2>/dev/null || echo unknown)
cat > "$PKG/PACKAGE.json" <<EOF
{
  "name": "taggart",
  "version": "$VERSION",
  "commit": "$COMMIT",
  "platform": "$OS-$ARCH"
}
EOF

# Boot from the package, not the checkout: a new store, dialect/code, and the
# TypeScript and package.json extractors over a two-file tree.
SMOKE=$(mktemp -d)
trap 'rm -rf "$SMOKE"' EXIT
mkdir -p "$SMOKE/tree/src" "$SMOKE/run"
printf 'export function greet(name: string): string {\n  return "hi " + name;\n}\n' > "$SMOKE/tree/src/greet.ts"
printf '{ "name": "smoke", "version": "0.0.0" }\n' > "$SMOKE/tree/package.json"
cat > "$SMOKE/smoke.tgr" <<EOF
:install dialect/code $PKG/crates/taggart-testkit/fixtures/dialect-code.tg
:snapshot app:smoke $SMOKE/tree
:extract extractor:lsp app:smoke
:extract extractor:lsp-json app:smoke
:warnings
:shutdown
EOF
if ! (cd "$SMOKE" && TAGGART_HOME="$PKG" TAGGART_RUNTIME_DIR="$SMOKE/run" \
  "$PKG/target/release/taggart" --store "$SMOKE/smoke.db" --root "$PKG" --prebuilt --batch smoke.tgr) > "$SMOKE/out" 2>&1 \
  || ! grep -q 'committed mod:app:smoke/src/greet.ts IS Module' "$SMOKE/out"; then
  echo "the package did not boot and extract from $PKG:" >&2
  cat "$SMOKE/out" >&2
  exit 1
fi
echo "smoke: $(grep -c ' committed ' "$SMOKE/out") claims from $PKG"

# What the smoke run left: compiled laws are per machine, extractor caches per store.
rm -rf "$PKG/target/law-cache" "$PKG/target/source-cache"

tar -C "$OUT" -czf "$OUT/$NAME.tar.gz" taggart
if command -v sha256sum >/dev/null; then
  (cd "$OUT" && sha256sum "$NAME.tar.gz" > "$NAME.tar.gz.sha256")
else
  (cd "$OUT" && shasum -a 256 "$NAME.tar.gz" > "$NAME.tar.gz.sha256")
fi
echo "packed $OUT/$NAME.tar.gz ($(du -h "$OUT/$NAME.tar.gz" | cut -f1))"
