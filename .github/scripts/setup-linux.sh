#!/usr/bin/env bash
set -euo pipefail

# The build dependencies are Ubuntu packages. Hosted runners also configure
# third-party feeds, which can fail independently of the Ubuntu archive.
apt_sources=()
if [[ -r /etc/apt/sources.list.d/ubuntu.sources ]]; then
    apt_sources=(-o Dir::Etc::sourcelist=/etc/apt/sources.list.d/ubuntu.sources -o Dir::Etc::sourceparts=-)
fi

run_apt() {
    local attempt

    for attempt in 1 2 3; do
        if timeout 5m sudo env DEBIAN_FRONTEND=noninteractive apt-get \
            "${apt_sources[@]}" \
            -o Acquire::Retries=3 \
            -o Acquire::http::Timeout=30 \
            -o Acquire::https::Timeout=30 \
            "$@"; then
            return 0
        fi

        echo "apt-get attempt ${attempt} failed; retrying..." >&2
        sleep $((attempt * 5))
    done

    return 1
}

# Hosted images already supply many of these packages. Request only missing
# ones so apt does not upgrade the preinstalled toolchain on every test shard.
missing=()
for package in build-essential libasound2-dev libfontconfig-dev pkg-config xvfb xauth; do
    if [[ $(dpkg-query -W -f='${db:Status-Status}' "$package" 2>/dev/null) != installed ]]; then
        missing+=("$package")
    fi
done
if (( ${#missing[@]} )); then
    run_apt update
    run_apt install -y --no-install-recommends "${missing[@]}"
fi
