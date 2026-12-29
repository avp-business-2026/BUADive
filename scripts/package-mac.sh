#!/bin/sh
# Build BUA Dive.app, the zip used by the updater and a disk image.
#
# Signing (stable identity keeps macOS Accessibility / Screen Recording TCC grants across rebuilds):
#   BUADIVE_SIGN_IDENTITY='Apple Development: Your Name (TEAMID)' ./scripts/package-mac.sh
#   # or legacy alias:
#   SIGN_IDENTITY='Developer ID Application: …' ./scripts/package-mac.sh
#
# Bundle id is fixed in scripts/Info.plist as com.buadive.app — do not change it casually or TCC
# treats the next build as a different app.
#
# NOTARY_PROFILE names a `notarytool store-credentials` profile. Without a signing identity the
# app is ad-hoc signed for this Mac only (Accessibility must be re-granted after each rebuild).
set -eu
cd "$(dirname "$0")/.."
[ "$(uname -m)" = arm64 ] || { echo "Build on an Apple Silicon Mac" >&2; exit 1; }
SIGN_ID="${BUADIVE_SIGN_IDENTITY:-${SIGN_IDENTITY:-}}"

cargo build --locked --release -p buadive-app --bin buadive
release="${CARGO_TARGET_DIR:-target}/release"
version=$("$release/buadive" --version | cut -d' ' -f2)
stage="$release/macos"
app="$stage/BUA Dive.app"
rm -rf "$stage"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$stage/icon.iconset"
cp "$release/buadive" "$app/Contents/MacOS/buadive"

for size in 16 32 128 256 512; do
    sips -z $size $size assets/logo.png --out "$stage/icon.iconset/icon_${size}x${size}.png" >/dev/null
    sips -z $((size * 2)) $((size * 2)) assets/logo.png --out "$stage/icon.iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$stage/icon.iconset" -o "$app/Contents/Resources/buadive.icns"

sed "s/@VERSION@/$version/g" scripts/Info.plist > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"

# The hardened runtime is required for notarization. The entitlements allow the microphone and
# the voice libraries, which are downloaded after installation.
if [ -n "$SIGN_ID" ]; then
    echo "Signing with identity: $SIGN_ID (bundle id com.buadive.app)"
    codesign --force --timestamp --options runtime --entitlements scripts/entitlements.plist --sign "$SIGN_ID" "$app"
else
    echo "WARNING: Ad-hoc signing — macOS Accessibility / Screen Recording TCC resets every rebuild."
    echo "Set BUADIVE_SIGN_IDENTITY='Apple Development: Your Name (TEAMID)' to keep grants."
    codesign --force --sign - "$app"
fi
codesign --verify --strict "$app"
# Dump designated requirement so rebuilds can confirm the same identity/DR (TCC key).
echo "Designated requirement (keep stable across rebuilds to retain Accessibility):"
codesign -d -r- "$app" 2>&1 || true
echo "Bundle id: $(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$app/Contents/Info.plist" 2>/dev/null || echo com.buadive.app)"

zip="$release/BUA-Dive-macOS-arm64.zip"
dmg="$release/BUA-Dive-macOS-arm64.dmg"
rm -f "$zip" "$dmg"
if [ -n "${NOTARY_PROFILE:-}" ]; then
    ditto -c -k --keepParent "$app" "$stage/notarize.zip"
    xcrun notarytool submit "$stage/notarize.zip" --keychain-profile "$NOTARY_PROFILE" --wait
    xcrun stapler staple "$app"
fi
ditto -c -k --keepParent "$app" "$zip"
mkdir "$stage/dmg"
ditto "$app" "$stage/dmg/BUA Dive.app"
ln -s /Applications "$stage/dmg/Applications"
hdiutil create -quiet -volname "BUA Dive" -srcfolder "$stage/dmg" -format UDZO "$dmg"
shasum -a 256 "$zip" "$dmg"
