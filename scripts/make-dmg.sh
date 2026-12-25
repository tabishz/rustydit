#!/usr/bin/env bash
# Build Rustydit.app (via scripts/bundle-app.sh) and package it as a
# downloadable disk image: Rustydit.app + an /Applications shortcut +
# a README, compressed (UDZO).
#
# Usage: scripts/make-dmg.sh
# Env:
#   CODESIGN_IDENTITY  Signing identity for the app and the DMG
#                      (default: "-" ad-hoc). Set to a
#                      "Developer ID Application: ..." identity
#                      (see `security find-identity -v -p codesigning`)
#                      for a hardened-runtime build that Gatekeeper
#                      accepts once notarized.
#   NOTARY_PROFILE     Keychain profile from
#                      `xcrun notarytool store-credentials`. When
#                      set (and the identity is not ad-hoc), the DMG
#                      is submitted for notarization and the ticket
#                      is stapled.
#   SKIP_BUILD=1       Reuse the existing target/Rustydit.app.
#   OUT=<path>         Output DMG path (default target/Rustydit.dmg).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP_DIR="$ROOT/target/Rustydit.app"
OUT="${OUT:-$ROOT/target/Rustydit.dmg}"
IDENTITY="${CODESIGN_IDENTITY:--}"

cd "$ROOT"

if [ "${SKIP_BUILD:-0}" != "1" ]; then
  bash "$ROOT/scripts/bundle-app.sh"
fi

if [ ! -d "$APP_DIR" ]; then
  echo "error: $APP_DIR not found (run scripts/bundle-app.sh first)" >&2
  exit 1
fi
codesign --verify --deep --strict "$APP_DIR"

VERSION="$(plutil -extract CFBundleShortVersionString raw "$APP_DIR/Contents/Info.plist")"

if [ "$IDENTITY" = "-" ]; then
  OPEN_NOTE="This build is ad-hoc signed (not notarized), so macOS may
block it on first launch. Right-click Rustydit.app and choose Open,
then confirm Open — or use System Settings > Privacy & Security >
Open Anyway after the blocked launch."
else
  OPEN_NOTE="Signed with a Developer ID identity. If macOS still
blocks the first launch, use System Settings > Privacy &
Security > Open Anyway."
fi

STAGE="$(mktemp -d "${TMPDIR:-/tmp}/rustydit-dmg.XXXXXX")"
trap 'rm -rf "$STAGE"' EXIT

echo "==> staging DMG contents (version $VERSION)"
cp -R "$APP_DIR" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
cat > "$STAGE/README.txt" <<EOF
Rustydit $VERSION (macOS 14.0+, Apple silicon)

INSTALL
Drag Rustydit.app onto the Applications shortcut (or any folder).

$OPEN_NOTE
EOF

echo "==> creating $OUT"
rm -f "$OUT"
hdiutil create -volname "Rustydit" -srcfolder "$STAGE" -ov -format UDZO "$OUT"

echo "==> signing DMG with '$IDENTITY'"
codesign --force --sign "$IDENTITY" "$OUT"

if [ "$IDENTITY" != "-" ] && [ -n "${NOTARY_PROFILE:-}" ]; then
  echo "==> submitting DMG to Apple for notarization (profile: $NOTARY_PROFILE)"
  xcrun notarytool submit "$OUT" --keychain-profile "$NOTARY_PROFILE" --wait
  xcrun stapler staple "$OUT"
fi

echo "==> verifying DMG"
hdiutil verify "$OUT" >/dev/null
codesign --verify "$OUT"

echo "==> done: $OUT"
ls -lh "$OUT"
if [ "$IDENTITY" = "-" ]; then
  echo "    note: ad-hoc signed only — downloaded copies will trip"
  echo "    Gatekeeper on first launch (see README.txt in the DMG)."
  echo "    For a distributable build, re-run with CODESIGN_IDENTITY"
  echo "    set to your Developer ID Application identity and"
  echo "    NOTARY_PROFILE set to a notarytool keychain profile."
fi
