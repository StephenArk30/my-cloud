#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

cargo +nightly llvm-cov --manifest-path "$ROOT/Cargo.toml" --workspace --tests --branch \
  --json --summary-only --output-path "$ROOT/target/coverage-summary.json"
python3 "$ROOT/scripts/check_coverage.py" "$ROOT/target/coverage-summary.json" 80
pnpm --dir "$ROOT" --filter web coverage
