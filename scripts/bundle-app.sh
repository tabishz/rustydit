#!/usr/bin/env bash
# Build Rustydit in release mode and assemble target/Rustydit.app.
#
# Usage: scripts/bundle-app.sh
#        RUSTEDIT_PYTHON=1 scripts/bundle-app.sh   # also embed CPython
# Output: target/Rustydit.app. Signing: ad-hoc by default (fine for
# local development); set CODESIGN_IDENTITY to a Developer ID
# Application identity for a hardened-runtime, timestamped signature
# suitable for notarization (see scripts/make-dmg.sh).
#
# With RUSTEDIT_PYTHON=1 the build enables editor-app's `python`
# feature (PyO3; PYO3_PYTHON taken from `python3` on PATH) and then
# tries to make the bundle relocatable: the linked libpython dylib
# is copied into Contents/Frameworks and the executable's load
# command is rewritten to @rpath/libpython3.X.dylib with an
# @loader_path/../Frameworks rpath. If ANY step of that fails, the
# script falls back to the default no-Python build (with a clear
# message) so the .app always launches either way.
set -euo pipefail

APP_NAME="Rustydit"
BUNDLE_ID="com.rustedit.editor"
MIN_SYSTEM="14.0"

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

# Host target (aarch64-apple-darwin on the M-series dev machines).
HOST="$(rustc -vV | sed -n 's/^host: //p')"
if [ -z "$HOST" ]; then
  echo "error: could not determine rustc host target" >&2
  exit 1
fi
BIN="$ROOT/target/$HOST/release/editor-app"

build_plain() {
  echo "==> cargo build --release --target $HOST -p editor-app"
  cargo build --release --target "$HOST" -p editor-app
}

# Optional Python-enabled build (opt-in; default builds need no
# Python at all). PYTHON_ENABLED stays 0 on any failure.
PYTHON_ENABLED=0
if [ "${RUSTEDIT_PYTHON:-0}" = "1" ]; then
  PYBIN="$(command -v python3 || true)"
  if [ -z "$PYBIN" ]; then
    echo "==> RUSTEDIT_PYTHON=1 but python3 not found on PATH; falling back to the no-Python build"
  elif PYO3_PYTHON="$PYBIN" cargo build --release --target "$HOST" -p editor-app --features python; then
    PYTHON_ENABLED=1
    echo "==> python-enabled build succeeded (PYO3_PYTHON=$PYBIN)"
  else
    echo "==> python-enabled build FAILED; falling back to the no-Python build"
  fi
fi

# Workspace version for the bundle metadata (fall back to 0.1.2).
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)"
if [ -z "$VERSION" ]; then
  VERSION="0.1.2"
fi

APP_DIR="$ROOT/target/$APP_NAME.app"
MACOS_DIR="$APP_DIR/Contents/MacOS"
RESOURCES_DIR="$APP_DIR/Contents/Resources"
FRAMEWORKS_DIR="$APP_DIR/Contents/Frameworks"

assemble() {
  echo "==> assembling $APP_DIR (version $VERSION)"
  rm -rf "$APP_DIR"
  mkdir -p "$MACOS_DIR" "$RESOURCES_DIR"
  cp "$BIN" "$MACOS_DIR/$APP_NAME"
  chmod +x "$MACOS_DIR/$APP_NAME"
  if [ -f "$ROOT/assets/icon/$APP_NAME.icns" ]; then
    cp "$ROOT/assets/icon/$APP_NAME.icns" "$RESOURCES_DIR/$APP_NAME.icns"
  fi

  cat > "$APP_DIR/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleName</key>
	<string>$APP_NAME</string>
	<key>CFBundleDisplayName</key>
	<string>$APP_NAME</string>
	<key>CFBundleExecutable</key>
	<string>$APP_NAME</string>
	<key>CFBundleIconFile</key>
	<string>$APP_NAME</string>
	<key>CFBundleIdentifier</key>
	<string>$BUNDLE_ID</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>$VERSION</string>
	<key>CFBundleVersion</key>
	<string>$VERSION</string>
	<key>LSMinimumSystemVersion</key>
	<string>$MIN_SYSTEM</string>
	<key>LSApplicationCategoryType</key>
	<string>public.app-category.productivity</string>
	<key>NSHighResolutionCapable</key>
	<true/>
	<key>CFBundleDocumentTypes</key>
	<array>
		<dict>
			<key>CFBundleTypeName</key>
			<string>Rustydit text document</string>
			<key>CFBundleTypeRole</key>
			<string>Editor</string>
			<key>LSHandlerRank</key>
			<string>Alternate</string>
			<key>LSItemContentTypes</key>
			<array>
				<string>public.text</string>
				<string>public.shell-script</string>
				<string>public.source-code</string>
				<string>public.json</string>
				<string>public.xml</string>
				<string>net.daringfireball.markdown</string>
			</array>
			<key>CFBundleTypeExtensions</key>
			<array>
				<string>txt</string><string>text</string><string>md</string><string>markdown</string>
				<string>rs</string><string>py</string><string>js</string><string>mjs</string><string>cjs</string>
				<string>ts</string><string>tsx</string><string>jsx</string><string>json</string><string>jsonc</string>
				<string>toml</string><string>yaml</string><string>yml</string><string>html</string><string>htm</string>
				<string>css</string><string>scss</string><string>less</string><string>sh</string><string>bash</string>
				<string>zsh</string><string>rb</string><string>go</string><string>c</string><string>h</string>
				<string>cpp</string><string>cc</string><string>hpp</string><string>java</string><string>cs</string>
				<string>php</string><string>swift</string><string>kt</string><string>scala</string><string>pl</string>
				<string>lua</string><string>r</string><string>sql</string><string>xml</string><string>csv</string>
				<string>log</string><string>ini</string><string>cfg</string><string>conf</string><string>lock</string>
				<string>env</string><string>groovy</string><string>ps1</string><string>bat</string><string>cmd</string>
			</array>
		</dict>
	</array>
</dict>
</plist>
EOF
}

SIGN_IDENTITY="${CODESIGN_IDENTITY:--}"

sign() {
  if [ "$SIGN_IDENTITY" = "-" ]; then
    echo "==> ad-hoc codesigning $APP_DIR"
    codesign --force --deep --sign - "$APP_DIR"
  else
    echo "==> codesigning $APP_DIR with '$SIGN_IDENTITY' (hardened runtime)"
    codesign --force --deep --options runtime --timestamp --sign "$SIGN_IDENTITY" "$APP_DIR"
  fi
  codesign --verify --deep --strict "$APP_DIR"
}

# Relocatable-libpython packaging for a python-enabled binary
# already copied into the .app. Returns non-zero on any failure;
# the caller then rebuilds plain. Uses the actual dylib file name
# from the binary's own load commands (e.g. libpython3.13.dylib).
embed_libpython() {
  local exe="$1"
  local libref libname libsrc
  libref="$(otool -L "$exe" | grep -E 'libpython[0-9]+\.[0-9]+\.dylib' | awk '{print $1}' | head -n 1 || true)"
  if [ -z "$libref" ]; then
    echo "    no libpython load command found in the binary" >&2
    return 1
  fi
  # Resolve the source dylib: absolute path, or via the python3
  # config dir when the reference is already @rpath-relative.
  if [ -f "$libref" ]; then
    libsrc="$libref"
  else
    libname="$(basename "$libref")"
    libsrc="$(python3 -c 'import sysconfig; print(sysconfig.get_config_var("LIBDIR"))' 2>/dev/null || true)/$libname"
    if [ ! -f "$libsrc" ]; then
      echo "    libpython source not found (ref=$libref, tried $libsrc)" >&2
      return 1
    fi
    echo "    binary references $libref; source dylib: $libsrc"
  fi
  libname="$(basename "$libsrc")"
  mkdir -p "$FRAMEWORKS_DIR"
  cp "$libsrc" "$FRAMEWORKS_DIR/$libname"
  echo "    copied $libsrc -> Contents/Frameworks/$libname"
  if [ "$libref" != "@rpath/$libname" ]; then
    install_name_tool -change "$libref" "@rpath/$libname" "$exe"
    echo "    rewrote load command to @rpath/$libname"
  fi
  if ! otool -l "$exe" | grep -q "@loader_path/../Frameworks"; then
    install_name_tool -add_rpath "@loader_path/../Frameworks" "$exe"
    echo "    added rpath @loader_path/../Frameworks"
  fi
  # Sign the dylib itself; the final --deep bundle signature below
  # then covers the executable and the rewritten load commands.
  codesign --force --sign "$SIGN_IDENTITY" "$FRAMEWORKS_DIR/$libname"
}

if [ "$PYTHON_ENABLED" = "1" ]; then
  assemble
  if embed_libpython "$MACOS_DIR/$APP_NAME"; then
    echo "==> bundling libpython into Contents/Frameworks succeeded"
  else
    echo "==> FAILED to embed libpython relocatably; falling back to the no-Python build"
    build_plain
    assemble
  fi
else
  build_plain
  assemble
fi

sign

echo "==> done: $APP_DIR"
echo "    launch with: open \"$APP_DIR\""
otool -L "$MACOS_DIR/$APP_NAME" | grep -i python || echo "    (binary references no libpython — no-Python build)"
