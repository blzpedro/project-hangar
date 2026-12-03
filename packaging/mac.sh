#!/usr/bin/env bash
# Builds a universal (Apple Silicon + Intel) "Project Hangar.app" and wraps it in
# dist/Project-Hangar-<version>-macOS.dmg.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
VERSION="$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)"

rustup target add aarch64-apple-darwin x86_64-apple-darwin
for t in aarch64-apple-darwin x86_64-apple-darwin; do
  cargo build --release --target "$t"
done
mkdir -p target/universal dist
lipo -create -output target/universal/devpanel \
  target/aarch64-apple-darwin/release/devpanel target/x86_64-apple-darwin/release/devpanel

STAGE="$(mktemp -d)"
HANGAR_BIN="$PWD/target/universal/devpanel" HANGAR_APP_DIR="$STAGE" ./build-app.sh
ln -s /Applications "$STAGE/Applications"
hdiutil create -volname "Project Hangar" -srcfolder "$STAGE" -ov -format UDZO "dist/Project-Hangar-$VERSION-macOS.dmg"
