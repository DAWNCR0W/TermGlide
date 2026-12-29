#!/bin/bash
# Use only disposable files and stand-ins for all Apple services.
set -euo pipefail
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
export RUNNER_TEMP="$root"
script="$(dirname "$0")/sign-macos.sh"
binary="$root/termglide"
printf '%s\n' 'fixture' > "$binary"
chmod +x "$binary"
unset MACOS_CERTIFICATE_BASE64 MACOS_CERTIFICATE_PASSWORD APPLE_API_KEY_BASE64
unset APPLE_API_KEY_ID APPLE_API_ISSUER_ID

security() {
    case "$1" in
        list-keychains)
            if [[ $# == 3 ]]; then
                printf '    "%s"\n' '/existing keychain' '/second'
            elif [[ "$5" == '/existing keychain' && "$6" == '/second' ]]; then
                touch "$root/restored"
            fi
            ;;
        delete-keychain) touch "$root/deleted" ;;
        import) [[ "$scenario" != 'bad-cert' ]] ;;
        find-identity)
            echo '1) AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA "Developer ID Application: Fixture"'
            ;;
    esac
}
codesign() {
    [[ "$*" == *'--options runtime --timestamp'* || "$*" == *'--verify --strict'* ]]
}
ditto() {
    [[ "$4" == "$binary" ]] || return 1
    touch "$5"
}
xcrun() {
    [[ "$1" == 'notarytool' && "$2" == 'submit' && -f "$3" && -f "$5" ]] || return 1
    case "$scenario" in
        invalid) echo '{"status":"Invalid"}' ;;
        offline) return 1 ;;
        *) echo '{"status":"Accepted"}' ;;
    esac
}
base64() {
    [[ "$1" == '-D' ]] || return 1
    cat
}

export -f security codesign ditto xcrun base64
export root binary scenario
run() {
    bash "$script" "$binary" > "$root/log" 2>&1
}
run
grep -q 'Keeping the build signature' "$root/log"
export MACOS_CERTIFICATE_BASE64=fixture
if run; then exit 1; fi
grep -q 'Incomplete' "$root/log"
export MACOS_CERTIFICATE_PASSWORD=fixture-password APPLE_API_KEY_BASE64=fixture-key
export APPLE_API_KEY_ID=TESTKEY001 APPLE_API_ISSUER_ID=00000000-0000-0000-0000-000000000000
for scenario in accepted invalid offline bad-cert; do
    rm -f "$root/restored" "$root/deleted"
    if [[ "$scenario" == accepted ]]; then
        run
        grep -q 'notarization accepted' "$root/log"
    elif run; then
        exit 1
    fi
    [[ -f "$root/restored" && -f "$root/deleted" ]]
    [[ -z "$(find "$root" -type d -name 'termglide-sign.*' -print)" ]]
    if grep -q 'fixture-password\|fixture-key' "$root/log"; then exit 1; fi
done
echo 'macOS signing tests passed.'
