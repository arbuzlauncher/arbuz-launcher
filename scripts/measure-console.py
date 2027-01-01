"""Profile a full 2,000-line game console in an offline production build.

Run pnpm build, then python3 scripts/measure-console.py [--baseline OLD_DIST].
Use the same Chromium and idle machine for both builds. No timing thresholds.
"""
import argparse
import os
import runpy
from pathlib import Path
from statistics import median

from playwright.sync_api import sync_playwright

HERE = Path(__file__).resolve().parent
frontend = runpy.run_path(str(HERE / "test-frontend-ipc.py"))
launch = runpy.run_path(str(HERE / "test-launch-desktop-ui.py"))


def script_time(cdp):
    metrics = cdp.send("Performance.getMetrics")["metrics"]
    return next(m["value"] for m in metrics if m["name"] == "ScriptDuration")


def measure(browser, dist):
    frontend["local_assets"].__globals__["DIST"] = dist.resolve()
    page = browser.new_page(reduced_motion="reduce")
    page.route("**/*", frontend["local_assets"])
    page.add_init_script(frontend["SETUP"] + launch["launch_controls"]())
    cdp = page.context.new_cdp_session(page)
    cdp.send("Performance.enable")
    page.goto(frontend["URL"])
    dialog = launch["active_console"](page)
    page.evaluate("""() => {
        window.feed = (start, count) => {
            for (let i = start; i < start + count; i++) emitLine("a", "[INFO] Line " + i);
        };
        feed(0, 2000);
    }""")
    rows = dialog.locator(".con-line")
    rows.nth(1999).wait_for(state="attached")
    page.evaluate("""() => {
        window.changes = {inserted: 0, rewritten: 0};
        const log = document.querySelector(".game-console .con-line").parentNode;
        const observer = new MutationObserver(records => {
            for (const change of records) {
                if (change.type === "characterData") changes.rewritten++;
                else changes.inserted += change.addedNodes.length;
            }
        });
        observer.observe(log, {childList: true, subtree: true, characterData: true});
    }""")
    before = script_time(cdp)
    # Wait for each commit so a slower build cannot coalesce more bursts.
    for start in range(2000, 2800, 40):
        page.evaluate("i => feed(i, 40)", start)
        page.wait_for_function(
            """i => document.querySelector(".game-console .con-line:last-child")
                ?.textContent === "[INFO] Line " + i""", arg=start + 39)
    duration = 1000 * (script_time(cdp) - before)
    changes = page.evaluate("changes")
    assert rows.all_text_contents() == [f"[INFO] Line {i}" for i in range(800, 2800)]
    page.close()
    return dict(script_ms=duration, **changes)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--rounds", type=int, default=5)
    args = parser.parse_args()
    if args.rounds < 1:
        parser.error("--rounds must be at least one")
    dists = [frontend["DIST"]]
    if args.baseline:
        dists.insert(0, args.baseline)
    samples = {dist: [] for dist in dists}
    with sync_playwright() as pw:
        with pw.chromium.launch(executable_path=os.getenv("FRONTEND_CHROMIUM")) as browser:
            for n in range(args.rounds):
                for dist in (dists if n % 2 == 0 else reversed(dists)):
                    samples[dist].append(measure(browser, dist))
    for dist, runs in samples.items():
        print(dist, {k: round(median(r[k] for r in runs), 2) for k in runs[0]})
