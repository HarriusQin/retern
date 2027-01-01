#!/bin/sh
# Run from the repository root on the Linux client. stdout is one JSON record per run.
set -eu
test "$#" -eq 3 || { echo 'usage: sh experiments/economics/collect.sh HOST IP REMOTE' >&2; exit 2; }
lab=$(mktemp -d "$PWD/target/cost-meter.XXXXXXXX")
trap 'rm -rf -- "$lab"' EXIT
mkdir "$lab/scripts"
cp scripts/*.py "$lab/scripts/"
patch -s -d "$lab" -p1 < experiments/economics/meter.patch
run=0
measure() {
    run=$((run + 1))
    if [ "$run" -le "${SKIP:-0}" ] || [ "$run" -gt "${UNTIL:-54}" ]; then return; fi
    echo "run $1 $2 $3 idle=$4" >&2
    python3 "$lab/scripts/bench.py" "$host" "$ip" "$remote" --cost --via "$1" \
      --app "$2" --period-ms 80 --samples "$3" --idle-s "$4"
}
host=$1
ip=$2
remote=$3
i=0
for n in 16 16 16 48
do
    for app in echo scroll nvim paste codex claude
    do
        if [ $(( (i + n / 16 + i / 6) % 2 )) = 0 ]; then
            modes="ssh relay-session"
        else
            modes="relay-session ssh"
        fi
        for via in $modes
        do
            measure "$via" "$app" "$n" 0
        done
        i=$((i + 1))
    done
done
for via in relay-session ssh ssh relay-session relay-session ssh
do
    measure "$via" echo 16 24
done
