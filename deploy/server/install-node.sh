#!/usr/bin/env bash
# Run as administrator from a verified, administrator-controlled Linux release.
set -euo pipefail
PATH=/usr/sbin:/usr/bin:/sbin:/bin

die() {
    echo "install-node: $*" >&2
    exit 1
}

[[ $(uname -s) == Linux && $EUID == 0 ]] || die "requires a Linux administrator"
[[ $# == 1 && ($1 == install || $1 == uninstall) ]] || die "usage: install-node.sh install|uninstall"

bin=/usr/local/bin/lina-node
policy=/etc/apparmor.d/lina-node
restriction=/proc/sys/kernel/apparmor_restrict_unprivileged_userns
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
slice=/etc/systemd/system/linabuild.slice
limits=/etc/systemd/system/linabuild-limits.service

# A path attachment is safe only while other users cannot replace the executable.
for dir in /usr /usr/local /usr/local/bin; do
    [[ -d $dir && ! -L $dir && $(stat -c %u "$dir") == 0 ]] || die "expected a root-owned directory at $dir"
    mode=$(stat -c %a "$dir")
    (( (8#$mode & 022) == 0 )) || die "group or others can write $dir"
done
for target in "$bin" "$policy" "$slice" "$limits"; do
    [[ ! -L $target && (! -e $target || -f $target) ]] || die "unexpected file at $target"
done

remove_policy() {
    if [[ -f $policy ]]; then
        apparmor_parser -K -R "$policy"
        rm -- "$policy"
    fi
}

if [[ $1 == uninstall ]]; then
    [[ ! -e $bin ]] || cmp -s "$here/lina-node" "$bin" || die "use the release that installed $bin"
    remove_policy
    if [[ -f $slice ]]; then
        systemctl disable linabuild.slice
        rm -f -- "$slice" "$limits"
        systemctl daemon-reload
    fi
    rm -f -- "$bin"
    exit 0
fi

restricted=0
if [[ -r $restriction && $(<"$restriction") == 1 ]]; then
    apparmor_parser -Q -K "$here/lina-node.apparmor"
    restricted=1
else
    remove_policy
fi
install -o root -g root -m 0755 "$here/lina-node" "$bin"
if [[ -d /run/systemd/system && -f /sys/fs/cgroup/cgroup.controllers ]]; then
    cat >"$slice" <<UNIT
[Unit]
Description=LINA build containers
Wants=linabuild-limits.service

[Slice]
MemoryAccounting=yes
MemoryMax=75%
AllowedCPUs=$(tr ',' ' ' </sys/devices/system/cpu/possible)

[Install]
WantedBy=multi-user.target
UNIT
    # Only the container runtime's administrators can adjust the build budget.
    cat >"$limits" <<'UNIT'
[Unit]
Description=Allow the container administrators to size the LINA build slice
After=linabuild.slice
PartOf=linabuild.slice

[Service]
Type=oneshot
RemainAfterExit=yes
WorkingDirectory=/sys/fs/cgroup/linabuild.slice
ExecCondition=getent group docker
ExecStart=chgrp docker memory.max cpuset.cpus
ExecStart=chmod g+w memory.max cpuset.cpus
UNIT
    systemctl daemon-reload
    systemctl enable --now linabuild.slice
fi
if ((restricted)); then
    install -o root -g root -m 0644 "$here/lina-node.apparmor" "$policy"
    apparmor_parser -K -r "$policy"
fi
