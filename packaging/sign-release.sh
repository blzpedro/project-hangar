#!/usr/bin/env bash
# Signs the macOS image of a published release and uploads the signature, so
# installed apps offer the update. Run on the owner's Mac, after the release
# workflow has published, and only for a release you started yourself.
#   ./packaging/sign-release.sh v1.2.3
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

REPO="blzpedro/project-hangar"
KEY="$HOME/.config/project-hangar/release-key"
PUB="assets/release-key.pub"
IDENTITY="project-hangar"
NAMESPACE="project-hangar-release"

die() { echo "$1" >&2; exit 1; }

TAG="${1:-}"
[[ "$TAG" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "usage: $0 v1.2.3"
grep -q '^ssh-ed25519 ' "$PUB" || die "$PUB still holds the placeholder: put your public key there first."
[[ -f "$KEY" ]] || die "no private key at $KEY (see the README)."

DMG="Project-Hangar-${TAG#v}-macOS.dmg"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

gh release download "$TAG" --repo "$REPO" --pattern "$DMG" --dir "$WORK"
# ssh-keygen asks for the passphrase itself.
ssh-keygen -Y sign -f "$KEY" -n "$NAMESPACE" "$WORK/$DMG"

# The signature must pass with the key the app was built with.
printf '%s namespaces="%s" %s\n' "$IDENTITY" "$NAMESPACE" "$(grep '^ssh-ed25519 ' "$PUB")" > "$WORK/allowed_signers"
ssh-keygen -Y verify -f "$WORK/allowed_signers" -I "$IDENTITY" -n "$NAMESPACE" -s "$WORK/$DMG.sig" < "$WORK/$DMG" \
  || die "the signature does not match $PUB: nothing was uploaded."

gh release upload "$TAG" "$WORK/$DMG.sig" --repo "$REPO"
echo "✓ $DMG.sig uploaded to $TAG"
