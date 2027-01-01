#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if command -v gitleaks >/dev/null 2>&1; then
  gitleaks "$@" --source "$ROOT" --redact
else
  docker run --rm -v "$ROOT:/repo" zricethezav/gitleaks:v8.24.3 "$@" --source /repo --redact
fi
