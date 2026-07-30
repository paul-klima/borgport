#!/usr/bin/env bash
#
# Build the portable borgport release bundle:
#   borgport-<version>-x86_64.tgz  →  unpack onto a stick, then `borgport init`.
#
# Bundles the borgport binary + activate.sh + config templates + docs + man
# page, and (unless BUNDLE_TOOLS=0) downloads pinned, portable builds of the
# helper tools (borg, age, delta, difft) into bin/.
set -euo pipefail
cd "$(dirname "$0")/.."

TARGET="x86_64-unknown-linux-musl"
VERSION="$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)"
DIST="dist/borgport"

# Pinned helper-tool versions.
BORG_VER="1.4.4"
AGE_VER="1.2.1"
DELTA_VER="0.18.2"

rm -rf dist
mkdir -p "$DIST/bin" "$DIST/config" "$DIST/docs" "$DIST/man"

echo "==> building borgport ($TARGET)"
cargo build --release --target "$TARGET"
cp "target/$TARGET/release/borgport" "$DIST/bin/"

echo "==> assembling bundle"
cp assets/activate.sh "$DIST/"
chmod +x "$DIST/activate.sh"   # so `./activate.sh` hits the source-me guard
cp templates/config.toml "$DIST/config/config.toml"
cp templates/projects.toml "$DIST/config/projects.toml"
cp README.md "$DIST/"
cp docs/*.md "$DIST/docs/" 2>/dev/null || true
cp man/borgport.1 "$DIST/man/" 2>/dev/null || true

if [ "${BUNDLE_TOOLS:-1}" = "1" ]; then
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT

    echo "==> fetching borg $BORG_VER"
    curl -fsSL -o "$DIST/bin/borg" \
        "https://github.com/borgbackup/borg/releases/download/$BORG_VER/borg-linux-glibc231-x86_64"

    echo "==> fetching age $AGE_VER"
    curl -fsSL "https://github.com/FiloSottile/age/releases/download/v$AGE_VER/age-v$AGE_VER-linux-amd64.tar.gz" \
        | tar xz -C "$tmp"
    cp "$tmp/age/age" "$DIST/bin/age"

    echo "==> fetching delta $DELTA_VER"
    curl -fsSL "https://github.com/dandavison/delta/releases/download/$DELTA_VER/delta-$DELTA_VER-x86_64-unknown-linux-musl.tar.gz" \
        | tar xz -C "$tmp"
    cp "$tmp"/delta-*/delta "$DIST/bin/delta"

    echo "==> fetching difftastic (latest)"
    curl -fsSL "https://github.com/Wilfred/difftastic/releases/latest/download/difft-x86_64-unknown-linux-musl.tar.gz" \
        | tar xz -C "$tmp"
    cp "$tmp/difft" "$DIST/bin/difft"

    chmod +x "$DIST/bin/"*
else
    echo "==> BUNDLE_TOOLS=0: skipping borg/age/delta/difft (add them to bin/ yourself)"
fi

OUT="borgport-$VERSION-x86_64.tgz"
tar czf "$OUT" -C dist borgport
echo "==> wrote $OUT"
tar tzf "$OUT" | sed 's/^/    /'
