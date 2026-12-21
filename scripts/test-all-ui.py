"""One local/CI entry point for all offline Chromium regression suites.
Start the dev server on port 1420 and the built preview on port 4173 first.
Set FRONTEND_CHROMIUM to override Playwright's browser.
"""
import os
from pathlib import Path
import subprocess
import sys

here = Path(__file__).resolve().parent
chromium = os.environ.get("FRONTEND_CHROMIUM")
browser_arg = ["--chromium", chromium] if chromium else []
# Known CLI overrides; production fixture suites use FRONTEND_CHROMIUM.
suites = {
    "test-ui-smoke.py": ["--preview", "http://127.0.0.1:4173", *browser_arg],
    "test-updater-ui.py": browser_arg,
    "test-frontend-ipc.py": [],
    "test-accounts-ui.py": [],
    "test-ui-audit.py": [],
    "test-world-profile-ui.py": browser_arg,
    "test-launch-settings.py": browser_arg,
}
for pattern in ("test-*-ui.py", "test-profile-*.py"):
    for path in sorted(here.glob(pattern)):
        if path.name != Path(__file__).name:
            suites.setdefault(path.name, [])
for script, args in suites.items():
    subprocess.run([sys.executable, here / script, *args], check=True)
