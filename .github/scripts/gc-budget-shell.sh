#!/usr/bin/env bash
set -euo pipefail

# Linux allows unprivileged cgroup migration within a delegated subtree. Start
# the measurement shell in a sibling of the budget cgroups its children enter.
export GC_CGROUP_PARENT
GC_CGROUP_PARENT=$(sudo mktemp -d /sys/fs/cgroup/ristretto-gc-XXXXXXXX)
cleanup() {
    sudo rmdir "$GC_CGROUP_PARENT/launcher" "$GC_CGROUP_PARENT"
}
trap cleanup EXIT
sudo mkdir "$GC_CGROUP_PARENT/launcher"
sudo sh -c 'echo "+cpu +memory" > "$1/cgroup.subtree_control"' sh "$GC_CGROUP_PARENT"
sudo chown "$(id -u):$(id -g)" "$GC_CGROUP_PARENT" "$GC_CGROUP_PARENT/cgroup.procs"
(
    sudo sh -c 'echo "$1" > "$2/launcher/cgroup.procs"' sh "$BASHPID" "$GC_CGROUP_PARENT"
    exec bash --noprofile --norc -eo pipefail "$1"
)
