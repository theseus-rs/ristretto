#!/usr/bin/env bash
set -euo pipefail

# The build dependencies are Ubuntu packages. Hosted runners also configure
# third-party feeds, which can fail independently of the Ubuntu archive.
apt_sources=()
if [[ -r /etc/apt/sources.list.d/ubuntu.sources ]]; then
    candidate=(-o Dir::Etc::sourcelist=/etc/apt/sources.list.d/ubuntu.sources -o Dir::Etc::sourceparts=-)
    if [[ -n $(apt-get "${candidate[@]}" --print-uris update 2>/dev/null || true) ]]; then
        apt_sources=("${candidate[@]}")
    fi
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

install_missing() {
    run_apt update && run_apt install -y --no-install-recommends "${missing[@]}"
}

# Hosted images already supply many of these packages. Request only missing
# ones so apt does not upgrade the preinstalled toolchain on every test shard.
missing=()
for package in build-essential cmake libasound2-dev libfontconfig-dev lld pkg-config xvfb xauth; do
    if [[ $(dpkg-query -W -f='${db:Status-Status}' "$package" 2>/dev/null) != installed ]]; then
        missing+=("$package")
    fi
done
if (( ${#missing[@]} )); then
    if install_missing; then
        exit 0
    fi
    if (( ${#apt_sources[@]} )); then
        echo "Retrying apt-get with default system sources..." >&2
        apt_sources=()
        if install_missing; then
            exit 0
        fi
    fi

    # A hosted image can have no working Ubuntu package indexes at all.
    echo "Retrying apt-get with the signed Ubuntu archive..." >&2
    source /etc/os-release
    case "$(dpkg --print-architecture)" in
        amd64*|i386) archive=https://archive.ubuntu.com/ubuntu ;;
        *) archive=https://ports.ubuntu.com/ubuntu-ports ;;
    esac
    sources=$(mktemp --suffix=.sources)
    trap 'rm -f "$sources"' EXIT
    cat > "$sources" <<EOF
Types: deb
URIs: $archive
Suites: $VERSION_CODENAME $VERSION_CODENAME-updates $VERSION_CODENAME-security
Components: main universe
Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg
EOF
    apt_sources=(-o "Dir::Etc::sourcelist=$sources" -o Dir::Etc::sourceparts=-)
    install_missing
fi
