#!/bin/bash
# Run on a disposable macOS release runner before packaging the executable.
set +x
set -euo pipefail
umask 077

fail() {
    printf '%s\n' "$1" >&2
    exit 1
}

binary=$1
[[ -f "$binary" && -x "$binary" ]] || fail 'Missing macOS executable.'
secrets=(MACOS_CERTIFICATE_BASE64 MACOS_CERTIFICATE_PASSWORD APPLE_API_KEY_BASE64
         APPLE_API_KEY_ID APPLE_API_ISSUER_ID)
configured=0
for name in "${secrets[@]}"; do
    if [[ -n "${!name:-}" ]]; then
        configured=$((configured + 1))
        export -n "${name?}"
    fi
done
if (( configured == 0 )); then
    echo 'Apple signing is unconfigured. Keeping the build signature.'
    exit 0
fi
(( configured == ${#secrets[@]} )) || fail 'Incomplete macOS signing configuration.'
[[ "$APPLE_API_KEY_ID" =~ ^[A-Za-z0-9]+$ &&
   "$APPLE_API_ISSUER_ID" =~ ^[A-Fa-f0-9-]{36}$ ]] || fail 'Invalid App Store Connect identifiers.'

work=$(mktemp -d "${RUNNER_TEMP:-/tmp}/termglide-sign.XXXXXXXX")
keychain="$work/signing.keychain-db"
created=0
changed=0
previous=()
cleanup() {
    local result=$?
    trap - EXIT
    if (( changed )); then
        security list-keychains -d user -s ${previous[@]+"${previous[@]}"} >/dev/null 2>&1 || result=1
    fi
    if (( created )); then
        security delete-keychain "$keychain" >/dev/null 2>&1 || result=1
    fi
    rm -rf -- "$work" || result=1
    exit "$result"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

# Keep certificate data and passwords out of command traces and tool diagnostics.
printf '%s' "$MACOS_CERTIFICATE_BASE64" | base64 -D > "$work/cert.p12" 2>/dev/null ||
    fail 'Could not decode the signing certificate.'
printf '%s' "$APPLE_API_KEY_BASE64" | base64 -D > "$work/key.p8" 2>/dev/null ||
    fail 'Could not decode the App Store Connect key.'
unset MACOS_CERTIFICATE_BASE64 APPLE_API_KEY_BASE64

security list-keychains -d user > "$work/list"
while IFS= read -r line; do
    # security prints one quoted path per line, including paths with spaces.
    path=${line#*\"}
    previous+=("${path%\"}")
done < "$work/list"
password=$(openssl rand -hex 32)
changed=1
security create-keychain -p "$password" "$keychain" >/dev/null 2>&1 ||
    fail 'Could not create the temporary keychain.'
created=1
security unlock-keychain -p "$password" "$keychain" >/dev/null 2>&1 ||
    fail 'Could not unlock the temporary keychain.'
security import "$work/cert.p12" -k "$keychain" -P "$MACOS_CERTIFICATE_PASSWORD" \
    -T /usr/bin/codesign >/dev/null 2>&1 || fail 'Could not import the signing identity.'
unset MACOS_CERTIFICATE_PASSWORD
rm -f "$work/cert.p12"
security set-key-partition-list -S apple-tool:,apple: -s -k "$password" "$keychain" \
    >/dev/null 2>&1 || fail 'Could not authorize codesign.'
unset password
security list-keychains -d user -s "$keychain" ${previous[@]+"${previous[@]}"} >/dev/null 2>&1 ||
    fail 'Could not select the signing keychain.'

identity=$(security find-identity -v -p codesigning "$keychain" |
    awk '/"Developer ID Application: / {print $2}')
[[ "$identity" =~ ^[A-Fa-f0-9]{40}$ ]] || fail 'Expected exactly one Developer ID Application identity.'
codesign --force --sign "$identity" --keychain "$keychain" --options runtime \
    --timestamp --identifier org.TermGlide.TermGlide "$binary" >/dev/null 2>&1 ||
    fail 'Developer ID signing failed.'
codesign --verify --strict "$binary"
# Submit the exact signed binary. The release workflow packages it as a tarball.
ditto -c -k --norsrc "$binary" "$work/termglide.zip"
xcrun notarytool submit "$work/termglide.zip" --key "$work/key.p8" \
    --key-id "$APPLE_API_KEY_ID" --issuer "$APPLE_API_ISSUER_ID" \
    --wait --timeout 20m --output-format json > "$work/result.json" 2>/dev/null ||
    fail 'Apple notarization submission failed.'
/usr/bin/plutil -extract status raw -o - "$work/result.json" | grep -qx Accepted ||
    fail 'Apple did not accept the notarization submission.'
echo 'Developer ID signature verified and Apple notarization accepted.'
