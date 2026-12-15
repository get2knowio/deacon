#!/usr/bin/env bash
T=<G>/tools
S=<G>/src
O=<G>/out; mkdir -p $O
B='whoami; id -u; pwd'
run(){ id=$1; img=$2; shift 2; $T/go.sh $id $img -- "$@" > $O/$id.txt 2>&1; $T/clean.sh $id >> $O/$id.txt 2>&1; echo "finished $id $(df -h / | tail -1 | awk '{print $4}')"; }
run jsnode-pg none $S/jsnode-pg jsnode-pg compose 1 "$B; node --version; getent hosts db >/dev/null && echo db-resolves || echo db-unresolved"
run php-mariadb none $S/php-mariadb php-mariadb compose 1 "$B; php --version | head -1; mysql --version"
run astro-minimal none $S/astro astro dockerfile 1 "$B; pnpm --version; test -d node_modules && echo node_modules-present || echo node_modules-absent" .devcontainer/minimal/devcontainer.json
run n8n none $S/n8n n8n compose 1 "$B; node --version; pnpm --version; ls -d /home/node/.ssh /home/node/.n8n"
echo BATCH2 DONE
