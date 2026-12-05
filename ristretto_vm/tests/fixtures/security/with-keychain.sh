#!/usr/bin/env bash
# Expose an exportable test identity to the macOS user keychain search list.
set -eo pipefail
umask 077
work=$(mktemp -d)
chain="$work/identity.keychain-db"
saved=()
security list-keychains -d user > "$work/search-list"
while IFS= read -r line; do
    saved+=("$line")
done < <(sed -E 's/^[[:space:]]*"//; s/"[[:space:]]*$//' "$work/search-list")
cleanup() {
    security delete-keychain "$chain" 2>/dev/null || true
    security list-keychains -d user -s "${saved[@]}"
    rm -rf "$work"
}
trap cleanup EXIT
security create-keychain -p fixture-password "$chain"
security unlock-keychain -p fixture-password "$chain"
security set-keychain-settings -lut 3600 "$chain"
security list-keychains -d user -s "$chain" "${saved[@]}"
export RISTRETTO_TEST_KEYCHAIN_CERT="$work/cert.der"
keytool -genkeypair -J-Dkeystore.pkcs12.legacy -storetype PKCS12 -keystore "$work/identity.p12" \
    -storepass fixture-pass -alias fixture -keyalg RSA -keysize 2048 -dname "CN=Ristretto Test Identity"
keytool -exportcert -keystore "$work/identity.p12" -storepass fixture-pass -alias fixture \
    -file "$RISTRETTO_TEST_KEYCHAIN_CERT"
security import "$work/identity.p12" -f pkcs12 -P fixture-pass -A -k "$chain"
"$@"
