import json
import sys
from pathlib import Path

summary_path = Path(sys.argv[1])
minimum = float(sys.argv[2])
summary = json.loads(summary_path.read_text())
totals = summary["data"][0]["totals"]
failed = False
for metric in ("lines", "branches"):
    percent = totals[metric]["percent"]
    print(f"Rust {metric} coverage: {percent:.2f}%")
    if percent < minimum:
        failed = True
if failed:
    raise SystemExit(f"Rust coverage is below {minimum:.0f}%")
