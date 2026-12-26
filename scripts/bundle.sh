#!/bin/bash
# Builds "Nafru Swale Database Management.app" in the cargo target folder, signed for this Mac only.
# With SWALE_SIGN_IDENTITY alone it is signed for every Mac, without iCloud Keychain. With all three it may use that too:
#   SWALE_SIGN_IDENTITY  such as "Developer ID Application: Name (TEAMID)", see `security find-identity -v`
#   SWALE_TEAM_ID        the ten characters of the Apple team
#   SWALE_PROFILE        path of the Developer ID provisioning profile for com.nafru.swale
# Such an app still has to be notarized before it opens on another Mac without a warning.
set -euo pipefail

identity=${SWALE_SIGN_IDENTITY:-}
team=${SWALE_TEAM_ID:-}
profile=${SWALE_PROFILE:-}
if [[ -n "$team$profile" ]]; then
  [[ -n "$identity" && -n "$team" && -n "$profile" ]] ||
    { echo "SWALE_TEAM_ID and SWALE_PROFILE need each other and SWALE_SIGN_IDENTITY" >&2; exit 1; }
  [[ "$team" =~ ^[A-Z0-9]{10}$ ]] || { echo "SWALE_TEAM_ID is not a team id" >&2; exit 1; }
  [[ -f "$profile" ]] || { echo "There is no profile at $profile" >&2; exit 1; }
  profile=$(cd "$(dirname "$profile")" && pwd)/$(basename "$profile")
fi
cd "$(dirname "$0")/.."

# Cargo knows the target folder and the version, whatever the environment sets.
metadata=$(cargo metadata --format-version 1 --no-deps)
target_folder=$(plutil -extract target_directory raw - <<<"$metadata")
version=$(plutil -extract packages.0.version raw - <<<"$metadata")

cargo build --release --locked --features "${SWALE_FEATURES:-}"

# The Finder shows CFBundleDisplayName only while the file has the same name.
app="$target_folder/Nafru Swale Database Management.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$target_folder/release/swale" "$app/Contents/MacOS/swale"
cp brand/logo/Swale.icns "$app/Contents/Resources/Swale.icns"
cp LICENSE "$app/Contents/Resources/"
python3 scripts/licenses.py >"$app/Contents/Resources/Licenses.txt"
cp scripts/Info.plist "$app/Contents/Info.plist"
plutil -insert CFBundleShortVersionString -string "$version" "$app/Contents/Info.plist"
plutil -insert CFBundleVersion -string "$version" "$app/Contents/Info.plist"
# The oldest macOS that the linker allowed, so the Finder says it before the app fails to start.
minimum_macos=$(vtool -show-build "$app/Contents/MacOS/swale" | awk '$1 == "minos" { print $2 }')
plutil -insert LSMinimumSystemVersion -string "$minimum_macos" "$app/Contents/Info.plist"

# The hardened runtime keeps other programs from loading code into Swale and reading its passwords.
if [[ -n "$profile" ]]; then
  # macOS stops an app at its start when it claims something that its profile does not allow.
  entitlements=$(mktemp)
  trap 'rm -f "$entitlements"' EXIT
  sed "s/TEAM_ID/$team/g" scripts/Swale.entitlements >"$entitlements"
  cp "$profile" "$app/Contents/embedded.provisionprofile"
  codesign --force --options runtime --timestamp --entitlements "$entitlements" --sign "$identity" "$app"
elif [[ -n "$identity" ]]; then
  codesign --force --options runtime --timestamp --sign "$identity" "$app"
else
  codesign --force --options runtime --sign - "$app"
fi
codesign --verify --strict "$app"

echo "$app"
du -sh "$app" | cut -f 1
