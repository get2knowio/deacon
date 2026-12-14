#!/bin/sh
set -e
mkdir -p /usr/local/share/parity
echo "$_CONTAINER_USER" > /usr/local/share/parity/container-user
