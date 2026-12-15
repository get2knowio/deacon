#!/usr/bin/env bash
T=<G>/tools
S=<G>/src
O=<G>/out; mkdir -p $O
B='whoami; id -u; pwd'
run(){ id=$1; img=$2; shift 2; $T/go.sh $id $img -- "$@" > $O/$id.txt 2>&1; $T/clean.sh $id $img >> $O/$id.txt 2>&1; echo "finished $id"; }
run try-python mcr.microsoft.com/devcontainers/python:3-3.14-trixie $S/try-python try-python image 0 "$B; python --version; pip3 list 2>/dev/null | grep -i flask || echo flask-absent"
run try-go mcr.microsoft.com/devcontainers/go:2-1.27-trixie $S/try-go try-go image 0 "$B; go version"
run try-php mcr.microsoft.com/devcontainers/php:4-8.5-trixie $S/try-php try-php image 0 "$B; php --version | head -1"
run try-dotnet mcr.microsoft.com/devcontainers/dotnet:2-10.0-noble $S/try-dotnet try-dotnet image 0 "$B; dotnet --version"
run try-rust mcr.microsoft.com/devcontainers/rust:2-1-trixie $S/try-rust try-rust image 0 "$B; cargo --version"
run try-cpp none $S/try-cpp try-cpp dockerfile 1 "$B; cmake --version | head -1; gcc --version | head -1"
echo BATCH1 DONE
