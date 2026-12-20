#!/usr/bin/env bash
# The templateOption reference below is a placeholder that `templates apply` replaces.
# shellcheck disable=SC2154
# Optional DB migration helper — listed in `optionalPaths`, so the
# template consumer can choose to omit it.
echo "Migrating database for ${templateOption:projectName}..."
