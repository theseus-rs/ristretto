#!/usr/bin/env bash
# Use a disposable default keychain for identity lookup, storage and deletion.
set -eo pipefail
umask 077
work=$(mktemp -d)
chain="$work/identity.keychain-db"
saved_default=$(security default-keychain -d user | sed -E 's/^[[:space:]]*"//; s/"[[:space:]]*$//')
test -n "$saved_default"
saved=()
security list-keychains -d user > "$work/search-list"
while IFS= read -r line; do
    saved+=("$line")
done < <(sed -E 's/^[[:space:]]*"//; s/"[[:space:]]*$//' "$work/search-list")
cleanup() {
    security default-keychain -d user -s "$saved_default"
    security list-keychains -d user -s "${saved[@]}"
    security delete-keychain "$chain" 2>/dev/null || true
    rm -rf "$work"
}
trap cleanup EXIT
security create-keychain -p fixture-password "$chain"
security unlock-keychain -p fixture-password "$chain"
security set-keychain-settings -lut 3600 "$chain"
security list-keychains -d user -s "$chain"
security default-keychain -d user -s "$chain"
export RISTRETTO_TEST_KEYCHAIN_CERT="$work/cert.der"
keytool -genkeypair -J-Dkeystore.pkcs12.legacy -storetype PKCS12 -keystore "$work/identity.p12" \
    -storepass fixture-pass -alias fixture -keyalg RSA -keysize 2048 -dname "CN=Ristretto Test Identity"
keytool -exportcert -keystore "$work/identity.p12" -storepass fixture-pass -alias fixture \
    -file "$RISTRETTO_TEST_KEYCHAIN_CERT"
security import "$work/identity.p12" -f pkcs12 -P fixture-pass -A -k "$chain"
export RISTRETTO_TEST_KEYCHAIN_PKCS12="$work/roundtrip.p12"
keytool -genkeypair -storetype PKCS12 -keystore "$RISTRETTO_TEST_KEYCHAIN_PKCS12" \
    -storepass fixture-pass -alias roundtrip -keyalg RSA -keysize 2048 -dname "CN=Ristretto Round Trip"
"$@"
