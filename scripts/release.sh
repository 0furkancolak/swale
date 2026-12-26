#!/bin/bash
# Builds Nafru-Swale-<version>.dmg in the folder given: signed, notarized by Apple, and ready for other Macs.
#   SWALE_SIGN_IDENTITY=... SWALE_NOTARY_PROFILE=... scripts/release.sh <folder>
# The profile is a name given to `xcrun notarytool store-credentials`.
set -euo pipefail
: "${SWALE_SIGN_IDENTITY:?}" "${SWALE_NOTARY_PROFILE:?}"
folder=$(cd "${1:?Name the folder for the disk image}" && pwd)
cd "$(dirname "$0")/.."

app=$(scripts/bundle.sh | tee /dev/stderr | grep '\.app$')
version=$(plutil -extract CFBundleShortVersionString raw "$app/Contents/Info.plist")
image="$folder/Nafru-Swale-$version.dmg"
staging=$(mktemp -d)
trap 'rm -rf "$staging"' EXIT
notarize() { xcrun notarytool submit "$1" --keychain-profile "$SWALE_NOTARY_PROFILE" --wait --timeout 40m | tee "$staging/answer"; grep -q 'status: Accepted' "$staging/answer"; }

# The app gets its own ticket, so that it also opens without a connection after it was copied out.
ditto -c -k --keepParent "$app" "$staging/Swale.zip"
notarize "$staging/Swale.zip"
xcrun stapler staple "$app"

mkdir "$staging/image"
ditto "$app" "$staging/image/$(basename "$app")"
ln -s /Applications "$staging/image/Applications"
rm -f "$image"
hdiutil create -quiet -volname "Nafru Swale" -srcfolder "$staging/image" -format ULMO "$image"
codesign --timestamp --sign "$SWALE_SIGN_IDENTITY" "$image"
notarize "$image"
xcrun stapler staple "$image"
spctl --assess --type open --context context:primary-signature --verbose "$image"
echo "$image"
