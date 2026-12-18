#!/usr/bin/env bash
# Run on a disposable Linux runner with the systemd Docker driver.
set -euo pipefail
image=${1:?supply a local image with bash, coreutils and openssl}
id=linatest$$
slice=$id.slice
parent=/sys/fs/cgroup/$slice
[[ ! -e $parent ]]
service=$(</sys/devices/system/cpu/cpu0/topology/thread_siblings_list)
build=$(for file in /sys/devices/system/cpu/cpu[0-9]*/topology/thread_siblings_list; do
    group=$(<"$file")
    if [[ $group != "$service" ]]; then echo "$group"; fi
done | sort -u | head -2 | paste -sd, -)
[[ -n $build ]]
cleanup() {
    docker rm -f "$id-service" "$id-a" "$id-b"
    if [[ -d $parent ]]; then sudo -n systemctl stop "$slice"; fi
}
trap cleanup EXIT
docker run -d --network none --name "$id-service" --cpuset-cpus "$service" "$image" sleep 120
measure() {
    docker exec "$id-service" bash -ec '
        for i in {1..11}; do
            start=$(date +%s%N)
            head -c 268435456 /dev/zero | openssl dgst -sha256 >/dev/null
            echo $((($(date +%s%N)-start)/1000000))
        done' | sort -n | awk 'NR==6'
}
alone=$(measure)
for name in a b; do
    docker run -d --init --network none --name "$id-$name" --cgroup-parent "$slice" \
        --cpuset-cpus "$build" "$image" bash -ec 'exec openssl speed -seconds 90 sha256'
done
echo 1073741824 | sudo -n tee "$parent/memory.max"
echo "$build" | sudo -n tee "$parent/cpuset.cpus"
[[ $(<"$parent/memory.max") == 1073741824 ]]
loaded=$(measure)
for name in a b; do
    pid=$(docker inspect -f '{{.State.Pid}}' "$id-$name")
    [[ $(<"/proc/$pid/cgroup") == "0::/$slice/"* ]]
done
start=$(date +%s%N)
sudo -n systemctl stop "$slice"
elapsed=$((($(date +%s%N)-start)/1000000))
for name in a b; do
    [[ $(docker inspect -f '{{.State.Running}}' "$id-$name") == false ]]
done
[[ $(docker inspect -f '{{.State.Running}}' "$id-service") == true ]]
echo "service=$service builds=$build alone=${alone}ms loaded=${loaded}ms stopped=2 in ${elapsed}ms"
(( alone > 0 && loaded * 100 <= alone * 115 ))
