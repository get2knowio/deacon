#!/usr/bin/env bash
# usage: run.sh <id> <pristine-src> <basename> <shape> <do_build:0|1> <smoke-cmd> [config-rel-path]
# Runs as uid 1000. Order: read-configuration (both), deacon up/exec/down, reference up/exec/teardown,
# deacon warm re-up (whoami only), then build on both.
set -u
G=<G>
DEACON=$G/bin/deacon
id=$1; src=$2; bn=$3; shape=$4; do_build=$5; smoke=$6; cfg=${7:-}
R=$G/runs/$id
STEPS=${STEPS:-rc up warm build}
mkdir -p $R
log(){ echo "[$(date +%T)] $id: $*" | tee -a $R/steps.log; }
step(){ local side=$1 name=$2; shift 2; local d=$R/$side; local t0=$(date +%s)
  "$@" > $d/$name.out 2> $d/$name.err; local rc=$?
  echo $rc > $d/$name.rc; log "$side $name rc=$rc ($(( $(date +%s)-t0 ))s)"; return $rc; }
cfgarg(){ if [ -n "$cfg" ]; then echo "--config $1/$cfg"; fi; }
for side in ref deacon; do
  if [ ! -d $R/$side/$bn ]; then mkdir -p $R/$side; cp -a $src $R/$side/$bn; fi
done
WR=$R/ref/$bn; WD=$R/deacon/$bn
ctr_of(){ docker ps -aq --filter label=devcontainer.local_folder=$1 | head -1; }
teardown(){ local W=$1 side=$2 c proj
  for c in $(docker ps -aq --filter label=devcontainer.local_folder=$W); do
    proj=$(docker inspect -f '{{index .Config.Labels "com.docker.compose.project"}}' $c)
    if [ -n "$proj" ]; then echo "compose project $proj" >> $R/$side/teardown.log; docker compose -p "$proj" down -v --remove-orphans >> $R/$side/teardown.log 2>&1; fi
    docker rm -f -v $c >> $R/$side/teardown.log 2>&1
  done; }
if [[ " $STEPS " == *" rc "* ]]; then
  step ref rc devcontainer read-configuration --workspace-folder $WR $(cfgarg $WR)
  step deacon rc $DEACON read-configuration --workspace-folder $WD $(cfgarg $WD)
fi
if [[ " $STEPS " == *" up "* ]]; then
  step deacon up $DEACON up --workspace-folder $WD $(cfgarg $WD)
  c=$(ctr_of $WD); echo "$c" > $R/deacon/container_id; [ -n "$c" ] && docker inspect $c > $R/deacon/inspect.json
  step deacon exec $DEACON exec --workspace-folder $WD $(cfgarg $WD) -- sh -c "$smoke"
  step deacon exec_env $DEACON exec --workspace-folder $WD $(cfgarg $WD) -- sh -c 'env | sort'
  step deacon down $DEACON down --workspace-folder $WD $(cfgarg $WD) --remove --volumes
  c=$(ctr_of $WD); if [ -n "$c" ]; then log "deacon down left container(s)"; echo LEFT >> $R/deacon/teardown.log; teardown $WD deacon; fi
  for v in $(docker volume ls -q | grep "^${bn}-"); do echo "named volume left after deacon down: $v" >> $R/deacon/teardown.log; docker volume rm $v >> $R/deacon/teardown.log 2>&1; done
  step ref up devcontainer up --workspace-folder $WR $(cfgarg $WR)
  c=$(ctr_of $WR); echo "$c" > $R/ref/container_id; [ -n "$c" ] && docker inspect $c > $R/ref/inspect.json
  step ref exec devcontainer exec --workspace-folder $WR $(cfgarg $WR) sh -c "$smoke"
  step ref exec_env devcontainer exec --workspace-folder $WR $(cfgarg $WR) sh -c 'env | sort'
  teardown $WR ref
  for v in $(docker volume ls -q | grep "^${bn}-"); do echo "named volume after ref: $v" >> $R/ref/teardown.log; docker volume rm $v >> $R/ref/teardown.log 2>&1; done
fi
if [[ " $STEPS " == *" warm "* ]] && [ "$shape" = image ]; then
  mkdir -p $R/deacon_warm; cp -a $src $R/deacon_warm/$bn; WW=$R/deacon_warm/$bn
  step deacon_warm up $DEACON up --workspace-folder $WW $(cfgarg $WW) --skip-post-create
  step deacon_warm exec $DEACON exec --workspace-folder $WW $(cfgarg $WW) -- sh -c "$smoke"
  step deacon_warm exec_env $DEACON exec --workspace-folder $WW $(cfgarg $WW) -- sh -c 'env | sort'
  step deacon_warm down $DEACON down --workspace-folder $WW $(cfgarg $WW) --remove --volumes
  teardown $WW deacon_warm
fi
if [[ " $STEPS " == *" build "* ]] && [ "$do_build" = 1 ]; then
  step deacon build $DEACON build --workspace-folder $WD $(cfgarg $WD) --image-name g09-deacon-$id:latest
  docker image inspect g09-deacon-$id:latest > $R/deacon/build_image.json 2>/dev/null
  step ref build devcontainer build --workspace-folder $WR $(cfgarg $WR) --image-name g09-ref-$id:latest
  docker image inspect g09-ref-$id:latest > $R/ref/build_image.json 2>/dev/null
fi
log done
