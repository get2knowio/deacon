#!/usr/bin/env bash
# root wrapper: <id> <image-tags-to-make-cold...> -- run.sh args
id=$1; shift; while [ "$1" != "--" ]; do docker rmi "$1" >/dev/null 2>&1 && echo "cold: removed tag $1"; shift; done; shift
mkdir -p <G>/tmp; chown ubuntu:ubuntu <G>/tmp; sudo -u ubuntu -H env TMPDIR=<G>/tmp PATH=/opt/node22/bin:$PATH STEPS="${STEPS:-rc up warm build}" <G>/run.sh "$id" "$@"
python3 -I <G>/tools/compare.py "$id"
