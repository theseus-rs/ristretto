#!/usr/bin/env bash
# Run a command with an initialized, disposable PKCS#11 software token.
set -euo pipefail
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
umask 077
mkdir "$work/tokens"
export SOFTHSM2_CONF="$work/softhsm2.conf"
printf 'directories.tokendir = %s\nobjectstore.backend = file\nlog.level = ERROR\n' "$work/tokens" >"$SOFTHSM2_CONF"
softhsm2-util --module "$RISTRETTO_TEST_PKCS11_LIBRARY" --init-token --free --label ristretto --so-pin 12345678 --pin 123456 >/dev/null
"$@"
