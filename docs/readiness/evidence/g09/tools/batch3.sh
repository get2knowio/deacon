#!/usr/bin/env bash
T=<G>/tools
S=<G>/src
O=<G>/out; mkdir -p $O
B='whoami; id -u; pwd'
run(){ id=$1; img=$2; shift 2; $T/go.sh $id $img -- "$@" > $O/$id.txt 2>&1; $T/clean.sh $id >> $O/$id.txt 2>&1; echo "finished $id $(df -h / | tail -1 | awk '{print $4}')"; }
STEPS="rc up build" run discourse none $S/discourse discourse image 0 "$B; ls -ld node_modules /shared/postgres_data | awk '{print \$3, \$NF}'; echo PGUSER=\$PGUSER; test -f .vscode/settings.json && echo poststart-copied-settings || echo no-settings"
run try-java mcr.microsoft.com/devcontainers/java:3-25-trixie $S/try-java try-java image 1 "$B; java -version 2>&1 | head -1; mvn -v 2>&1 | head -1"
run cli none $S/cli cli image 1 "$B; go version"
run cpython none $S/cpython cpython image 0 "$B; python3 --version"
run deno none $S/deno deno dockerfile 1 "$B; deno --version | head -1"
run vscode none $S/vscode vscode dockerfile 1 "$B; node --version"
run core none $S/core core dockerfile 1 "$B; python3 --version"
run mastodon none $S/mastodon mastodon compose 1 "$B; ruby --version"
run try-sqlserver none $S/try-sqlserver try-sqlserver compose 1 "$B; dotnet --version"
echo BATCH3 DONE
