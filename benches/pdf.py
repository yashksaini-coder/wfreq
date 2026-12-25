#!/usr/bin/env python3
"""Run wfreq on every PDF in a folder and report failures, time, peak memory
and how the word count compares with pdftotext (poppler).

    cargo build --release && python3 benches/pdf.py <folder> [runs]

Prints a Markdown summary and writes per-file numbers to target/bench/pdf.csv.
Needs pdftotext and pdfinfo. Linux only (peak memory comes from wait4, in KiB).
"""
import collections
import csv
import os
import re
import resource
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

WFREQ = os.environ.get("WFREQ", "target/release/wfreq")
TIMEOUT = 120  # seconds per run
MEM_CAP = 6 << 30  # address space per run, so one bad PDF cannot exhaust the machine


def limit():
    resource.setrlimit(resource.RLIMIT_AS, (MEM_CAP, MEM_CAP))
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))


def run(cmd):
    """Returns (status, seconds, peak MiB, stderr)."""
    with tempfile.TemporaryFile() as err:
        start = time.perf_counter()
        p = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=err, preexec_fn=limit)
        timer = threading.Timer(TIMEOUT, p.kill)
        timer.start()
        _, status, usage = os.wait4(p.pid, 0)
        secs = time.perf_counter() - start
        timer.cancel()
        p.returncode = code = os.waitstatus_to_exitcode(status)
        err.seek(0)
        text = err.read().decode(errors="replace")
    if secs >= TIMEOUT:
        state = "timeout"
    else:
        state = {0: "ok", 1: "error", 101: "panic"}.get(code, f"exit {code}")
    return state, secs, usage.ru_maxrss / 1024, text


def words(stderr):
    m = re.search(r"Total words\s*: (\d+)", stderr)
    return int(m[1]) if m else 0


def counts(path):
    """Every word wfreq finds in a file, with its count."""
    out = subprocess.run([WFREQ, "-f", "csv", "-n", "10000000", path], capture_output=True, text=True,
                         preexec_fn=limit, timeout=TIMEOUT).stdout
    rows = csv.reader(out.splitlines()[1:])
    return collections.Counter({word: int(n) for _, word, n in rows})


def overlap(a, b):
    """Share of the words that both sides agree on, count by count (Dice), in percent."""
    return 200 * (a & b).total() / max(a.total() + b.total(), 1)


def measure(cmd, runs):
    """Fastest of `runs`; a failing file is not repeated."""
    best = run(cmd)
    for _ in range(runs - 1):
        if best[0] != "ok":
            break
        best = min(best, run(cmd), key=lambda r: r[1])
    return best


def main():
    folder, runs = Path(sys.argv[1]), int(sys.argv[2]) if len(sys.argv) > 2 else 3
    out = Path("target/bench")
    out.mkdir(parents=True, exist_ok=True)
    txt = out / "pdf.txt"
    rows = []
    for pdf in sorted(folder.glob("*.pdf")):
        info = subprocess.run(["pdfinfo", pdf], capture_output=True, text=True, errors="replace").stdout
        pages = re.search(r"Pages:\s+(\d+)", info)
        state, secs, mem, err = measure([WFREQ, "-v", pdf], runs)
        txt.unlink(missing_ok=True)
        p_state, p_secs, p_mem, _ = measure(["pdftotext", pdf, txt], runs)
        ref = words(run([WFREQ, "-v", txt])[3]) if p_state == "ok" else 0
        same = overlap(counts(pdf), counts(txt)) if state == p_state == "ok" else 0
        if state == "ok" and "could not be fully read" in err:
            state = "partial"
        rows.append(dict(file=pdf.name, mb=round(pdf.stat().st_size / 1e6, 2),
                         pages=int(pages[1]) if pages else 0, status=state,
                         secs=round(secs, 3), mib=round(mem, 1), words=words(err),
                         pdftotext_status=p_state, pdftotext_secs=round(p_secs, 3),
                         pdftotext_mib=round(p_mem, 1), pdftotext_words=ref, overlap=round(same, 2),
                         message="" if state == "ok" else err.strip()[-400:]))
        print(f"{state:8} {secs:7.2f}s {mem:7.0f} MiB  {pdf.name}", file=sys.stderr)
    with open(out / "pdf.csv", "w", newline="") as f:
        w = csv.DictWriter(f, rows[0])
        w.writeheader()
        w.writerows(rows)

    ok = [r for r in rows if r["status"] in ("ok", "partial")]
    print(f"{len(ok)} of {len(rows)} PDFs read, {sum(r['mb'] for r in rows):.0f} MB, "
          f"{sum(r['pages'] for r in rows)} pages\n")
    for state in sorted({r["status"] for r in rows} - {"ok"}):
        print(f"- {state}: {sum(r['status'] == state for r in rows)}")
    print("\n| Files read by wfreq | wfreq | pdftotext |\n| --- | ---: | ---: |")
    for label, key, fmt in [("Total time", "secs", sum), ("Median time", "secs", statistics.median),
                            ("Slowest file", "secs", max), ("Median peak memory", "mib", statistics.median),
                            ("Highest peak memory", "mib", max), ("Words", "words", sum)]:
        unit = {"secs": " s", "mib": " MiB", "words": ""}[key]
        digits = 2 if key == "secs" else 0
        a, b = (fmt(r[k] for r in ok) for k in (key, "pdftotext_" + key))
        print(f"| {label} | {a:,.{digits}f}{unit} | {b:,.{digits}f}{unit} |")
    off = [abs(r["words"] / max(r["pdftotext_words"], 1) - 1) for r in ok]
    print(f"\nWord count within 2% of pdftotext: {sum(x <= .02 for x in off)}, 2% to 6%: "
          f"{sum(.02 < x <= .06 for x in off)}, more: {sum(x > .06 for x in off)}")
    print(f"Word overlap with pdftotext: median {statistics.median(r['overlap'] for r in ok):.1f}%, "
          f"lowest {min(r['overlap'] for r in ok):.1f}%")


if __name__ == "__main__":
    main()
