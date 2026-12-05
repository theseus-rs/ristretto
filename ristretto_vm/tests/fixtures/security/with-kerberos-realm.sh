#!/usr/bin/env bash
# Run a command with a fresh MIT Kerberos ticket cache and service keytab.
set -euo pipefail
umask 077
realm=RISTRETTO.TEST
work=$(mktemp -d)
kdc_pid=
cleanup() {
    if [[ -n "$kdc_pid" ]]; then
        kill "$kdc_pid" 2>/dev/null || true
        wait "$kdc_pid" 2>/dev/null || true
    fi
    rm -rf "$work"
}
trap cleanup EXIT
export KRB5_CONFIG="$work/krb5.conf" KRB5_KDC_PROFILE="$work/kdc.conf"
export KRB5CCNAME="FILE:$work/cache" KRB5_KTNAME="FILE:$work/server.keytab" KRB5RCACHEDIR="$work"
port=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
cat > "$KRB5_CONFIG" <<EOF
[libdefaults]
 default_realm = $realm
 dns_lookup_kdc = false
 dns_canonicalize_hostname = false
 rdns = false
[realms]
 $realm = {
  kdc = 127.0.0.1:$port
 }
EOF
cat > "$KRB5_KDC_PROFILE" <<EOF
[kdcdefaults]
 kdc_listen = 127.0.0.1:$port
 kdc_tcp_listen = 127.0.0.1:$port
[realms]
 $realm = {
  database_name = $work/principal
  key_stash_file = $work/stash
  acl_file = $work/kadm5.acl
 }
[logging]
 kdc = FILE:$work/kdc.log
EOF
kdb5_util create -s -P fixture-only >/dev/null
for name in client service/localhost; do
    kadmin.local addprinc -randkey "$name" >/dev/null
done
kadmin.local ktadd -k "$work/client.keytab" client >/dev/null
kadmin.local ktadd -k "$work/server.keytab" service/localhost >/dev/null
krb5kdc -n -P "$work/pid" >"$work/server.log" 2>&1 &
kdc_pid=$!
for attempt in {1..30}; do
    if kinit -f -k -t "$work/client.keytab" "client@$realm" 2>"$work/kinit.log"; then
        break
    fi
    if ! kill -0 "$kdc_pid" 2>/dev/null || [[ "$attempt" == 30 ]]; then
        cat "$work/kinit.log" "$work/server.log" "$work/kdc.log" >&2
        exit 1
    fi
    sleep 0.2
done
kvno "service/localhost@$realm" >/dev/null
kill "$kdc_pid"
wait "$kdc_pid"
kdc_pid=
"$@"
