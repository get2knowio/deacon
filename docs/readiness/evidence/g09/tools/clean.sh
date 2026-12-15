#!/usr/bin/env bash
# clean.sh <basename> [extra image refs...]: remove images this study created for <basename>
G=<G>
bn=$1; shift
for i in $(docker images --format '{{.Repository}}:{{.Tag}}' | grep -E "^(vsc-${bn}-|g09-(ref|deacon)-)") "$@"; do docker rmi "$i" >/dev/null 2>&1 && echo "removed $i"; done
echo "--- remaining since baseline:"; docker images --no-trunc --format '{{.ID}} {{.Repository}}:{{.Tag}}' | sort | comm -13 $G/images.baseline -
docker ps -a --format '{{.ID}} {{.Names}} {{.Image}}'; docker volume ls -q; docker network ls --format '{{.Name}}' | grep -vxF -f $G/networks.baseline; df -h / | tail -1
