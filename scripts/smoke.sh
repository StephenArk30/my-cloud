#!/usr/bin/env bash
set -euo pipefail

PRIMARY_URL="${PRIMARY_URL:-http://127.0.0.1:8080}"
REPLICA_URL="${REPLICA_URL:-http://127.0.0.1:8081}"

for url in "$PRIMARY_URL" "$REPLICA_URL"; do
  curl --fail --silent --show-error "$url/health/live" >/dev/null
  curl --fail --silent --show-error "$url/health/ready" >/dev/null
  echo "healthy: $url"
done
