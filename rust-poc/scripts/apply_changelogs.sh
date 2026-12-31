#!/usr/bin/env bash
# Applies the project's existing Liquibase "formatted SQL" changelogs, in order, with plain psql.
# Usage: apply_changelogs.sh <psql-connection-url>
set -euo pipefail
dir="$(dirname "$0")/../../src/main/resources/db/changelog"
{ echo "$dir/changelog-initial.sql"; ls "$dir"/changelog-v*.sql | sort -t v -k2 -n -r | sort -V; } | while read -r f; do
  echo ">> $(basename "$f")"; psql "$1" -v ON_ERROR_STOP=1 -q -f "$f"
done
