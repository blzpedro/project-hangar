#!/usr/bin/env bash
# Builds the app and (re)assembles "Project Hangar.app" one level up from this
# folder (set HANGAR_APP_DIR to put it elsewhere, e.g. /Applications).
#   ./build-app.sh          build + bundle
#   ./build-app.sh --open   … and open it (only if it isn't already running)
set -euo pipefail

PANEL_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP="$(cd "${HANGAR_APP_DIR:-$PANEL_DIR/..}" && pwd)/Project Hangar.app"
CARGO_BIN="devpanel"        # cargo's binary name
BIN_NAME="project-hangar"   # CFBundleExecutable in assets/Info.plist
OPEN_AFTER=0
[[ "${1:-}" == "--open" ]] && OPEN_AFTER=1

export PATH="$HOME/.cargo/bin:$PATH"
command -v cargo >/dev/null || { echo "cargo not found (install rustup)" >&2; exit 1; }

# HANGAR_BIN: bundle a binary built elsewhere (packaging/mac.sh) instead.
if [[ -z "${HANGAR_BIN:-}" ]]; then
  echo "→ cargo build --release"
  cargo build --release --manifest-path "$PANEL_DIR/Cargo.toml"
fi

VERSION="$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$PANEL_DIR/Cargo.toml" | head -1)"
BUILD="$(date +%Y%m%d%H%M)"

mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$PANEL_DIR/assets/Info.plist" "$APP/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $VERSION" "$APP/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleVersion $BUILD" "$APP/Contents/Info.plist"
cp "$PANEL_DIR/assets/AppIcon.icns" "$APP/Contents/Resources/AppIcon.icns"

# Replace the binary atomically (new inode): a running app keeps its old copy
# instead of crashing because its executable changed under it.
TMP_BIN="$APP/Contents/MacOS/.$BIN_NAME.new"
cp "${HANGAR_BIN:-$PANEL_DIR/target/release/$CARGO_BIN}" "$TMP_BIN"
mv -f "$TMP_BIN" "$APP/Contents/MacOS/$BIN_NAME"

# Ad-hoc signature so macOS treats it as one consistent bundle.
codesign --force --deep --sign - "$APP" >/dev/null 2>&1 || echo "warning: codesign failed (app still runs locally)" >&2

echo "✓ $APP  v$VERSION ($BUILD)"

# Never quit the app from here: a scripted quit skips the confirmation and stops the stack.
if pgrep -f "$APP/Contents/MacOS/$BIN_NAME" >/dev/null; then
  echo "Project Hangar is running the previous version — quit it and reopen to use this build."
elif [[ "$OPEN_AFTER" -eq 1 ]]; then
  open "$APP"
fi
