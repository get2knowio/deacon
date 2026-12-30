#!/usr/bin/env python3
"""Runs the reference Dev Containers CLI's own mocha suite against the reference and against deacon.

Driven by run.sh, which prepares the reference checkout and the two tarballs; see docs/PARITY.md
("Running the reference CLI's own test suite"). Subcommands:

  check   compare classification.tsv with the suite's own `mocha --dry-run`; fail on any drift
  run     run the selected class-A tests once per side, in parallel lanes, cleaning up Docker after each
  report  turn the per-file mocha JSON into verdicts.json and report.md

Python standard library only. Every Docker object the cleanup removes is named by literal ID, and
only after it has been attributed to a run directory of this harness (see `cleanup_docker`).
"""

from __future__ import annotations

import argparse
import collections
import concurrent.futures
import datetime as dt
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

MOCHA = ["node", "node_modules/.bin/mocha", "-r", "./build/ts-register.js"]
SIDES = ("reference", "deacon")
# Images the suite runs directly with `docker run` (cli.set-up.test.ts). Unlabelled containers created during
# a run from one of these, or from a local image (no registry in its name, i.e. one a CLI or the suite built),
# belong to the run.
SUITE_RUN_IMAGES = ("alpine:3.17",)

print_lock = threading.Lock()


def log(msg: str) -> None:
    with print_lock:
        sys.stderr.write(f"[{dt.datetime.now():%H:%M:%S}] {msg}\n")
        sys.stderr.flush()


# --------------------------------------------------------------------------- classification


def load_classification(path: Path) -> list[dict]:
    rows = []
    for n, line in enumerate(path.read_text().splitlines(), 1):
        if not line.strip() or line.startswith("#"):
            continue
        parts = line.split("\t")
        if len(parts) != 4 or parts[0] not in ("A", "B", "C"):
            raise SystemExit(f"{path}:{n}: expected `class<TAB>disposition<TAB>file<TAB>title`")
        rows.append({"class": parts[0], "disposition": parts[1], "file": parts[2], "title": parts[3]})
    return rows


def suite_files(ref: Path) -> list[str]:
    return sorted(str(p.relative_to(ref)) for p in (ref / "src" / "test").rglob("*.test.ts"))


def dry_run_titles(ref: Path, file: str) -> list[str]:
    fd, name = tempfile.mkstemp(suffix=".json")
    os.close(fd)
    out = Path(name)
    subprocess.run(
        MOCHA + ["--dry-run", "--reporter", "json", "--reporter-option", f"output={out}", file],
        cwd=ref, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    data = json.loads(out.read_text())
    out.unlink()
    return [t["fullTitle"] for t in data["tests"]]


def cmd_check(a: argparse.Namespace) -> int:
    ref = Path(a.ref)
    rows = load_classification(Path(a.classification))
    want = collections.Counter((r["file"], r["title"]) for r in rows)
    got: collections.Counter = collections.Counter()
    for f in suite_files(ref):
        for t in dry_run_titles(ref, f):
            got[(f, t)] += 1
    missing = got - want
    stale = want - got
    for (f, t), n in sorted(missing.items()):
        print(f"UNCLASSIFIED  {f}  {t}  (x{n})")
    for (f, t), n in sorted(stale.items()):
        print(f"STALE         {f}  {t}  (x{n})")
    counts = collections.Counter(r["class"] for r in rows)
    print(f"classification: {sum(counts.values())} tests: A={counts['A']} B={counts['B']} C={counts['C']}")
    if missing or stale:
        print("classification.tsv does not match the suite at this pin; reclassify before running")
        return 1
    return 0


# --------------------------------------------------------------------------- selection


def selection(rows: list[dict], files: list[str], grep: str | None) -> dict[str, list[str]]:
    """Map each selected file to the class-A titles to run in it."""
    by_file: dict[str, list[str]] = collections.OrderedDict()
    extra = re.compile(grep) if grep else None
    for r in rows:
        if r["class"] != "A":
            continue
        if files and not any(sel in r["file"] for sel in files):
            continue
        if extra and not extra.search(r["title"]):
            continue
        titles = by_file.setdefault(r["file"], [])
        if r["title"] not in titles:
            titles.append(r["title"])
    return by_file


def mocha_grep(titles: list[str]) -> str:
    # mocha compiles --grep with `new RegExp(...)` and matches it against the fullTitle.
    return "^(?:" + "|".join(re.escape(t) for t in titles) + ")$"


def slug(file: str) -> str:
    return file.replace("src/test/", "").replace("/", "_").replace(".test.ts", "")


# --------------------------------------------------------------------------- docker cleanup


def docker(*args: str) -> str:
    r = subprocess.run(["docker", *args], capture_output=True, text=True)
    return r.stdout if r.returncode == 0 else ""


def docker_json_lines(*args: str) -> list[dict]:
    return [json.loads(line) for line in docker(*args).splitlines() if line.strip()]


def created_after(iso: str, since: float) -> bool:
    # Docker prints RFC 3339 with nanoseconds; trim to microseconds for fromisoformat.
    m = re.match(r"(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?(Z|[+-]\d\d:\d\d)?", iso)
    if not m:
        return False
    frac = (m.group(2) or ".0")[:7]
    tz = m.group(3) or "Z"
    stamp = dt.datetime.fromisoformat(m.group(1) + frac + ("+00:00" if tz == "Z" else tz))
    return stamp.timestamp() >= since - 1


def is_local_image(ref: str) -> bool:
    return "/" not in ref.split("@")[0].rsplit(":", 1)[0]


def cleanup_builders(docker_config: Path) -> list[str]:
    """Remove the buildx builders a run created (cli.build.test.ts creates some and removes them itself,
    unless a test failed first). Each run has its own DOCKER_CONFIG, so every builder it lists other than
    the daemon's own instances is the run's."""
    env = dict(os.environ, DOCKER_CONFIG=str(docker_config))
    out = subprocess.run(["docker", "buildx", "ls", "--format", "{{.Name}}"], capture_output=True, text=True, env=env)
    removed = []
    for name in {n.strip() for n in out.stdout.splitlines()}:
        if not name or name in ("default", "desktop-linux") or name.startswith(("\\_", "\\")):
            continue
        if subprocess.run(["docker", "buildx", "rm", "-f", name], capture_output=True, env=env).returncode == 0:
            removed.append(name)
    return removed


def cleanup_docker(run_root: Path | None, since: float) -> dict:
    """Remove what one run left behind, by literal ID, after attributing each object to it.

    With a `run_root` (after each file), a container belongs to the run if its `devcontainer.local_folder`
    or Compose working-dir label names a path under it. Without one (once, after every lane has finished,
    so a lane never removes another lane's live container), it belongs to the run if it carries neither
    label, was created after `since`, and runs an image the suite runs by name or a local image. Networks
    and volumes belong to it through the Compose projects of those containers.
    """
    root = str(run_root) if run_root else None
    removed = {"containers": [], "networks": [], "volumes": []}
    ids = docker("ps", "-aq", "--no-trunc").split()
    projects: set[str] = set()
    doomed = []
    if ids:
        for c in json.loads(docker("inspect", *ids) or "[]"):
            labels = c.get("Config", {}).get("Labels") or {}
            image = c.get("Config", {}).get("Image", "")
            folder = labels.get("devcontainer.local_folder", "")
            workdir = labels.get("com.docker.compose.project.working_dir", "")
            config_file = labels.get("com.docker.compose.project.config_files", "")
            if root:
                mine = folder.startswith(root) or workdir.startswith(root) or root in config_file
            else:
                # Containers the suite starts itself with `docker run` carry neither label.
                unlabelled = not folder and not labels.get("com.docker.compose.project")
                mine = unlabelled and created_after(c.get("Created", ""), since)
            if mine and not root:
                mine = image in SUITE_RUN_IMAGES or is_local_image(image)
            if mine:
                doomed.append(c["Id"])
                if labels.get("com.docker.compose.project"):
                    projects.add(labels["com.docker.compose.project"])
    if doomed:
        subprocess.run(["docker", "rm", "-f", "-v", *doomed], capture_output=True)
        removed["containers"] = doomed
    for p in sorted(projects):
        for n in docker("network", "ls", "-q", "--filter", f"label=com.docker.compose.project={p}").split():
            if subprocess.run(["docker", "network", "rm", n], capture_output=True).returncode == 0:
                removed["networks"].append(n)
        for v in docker("volume", "ls", "-q", "--filter", f"label=com.docker.compose.project={p}").split():
            if subprocess.run(["docker", "volume", "rm", v], capture_output=True).returncode == 0:
                removed["volumes"].append(v)
    return removed


def cleanup_networks_and_volumes(since: float) -> dict:
    """After every lane has finished: remove Compose networks with no endpoints, and dangling volumes
    (anonymous or Compose-labelled), that were created after `since`. A test that tears its own
    containers down with `docker rm -f` leaves these behind, and no label ties them to a checkout."""
    removed = {"networks": [], "volumes": []}
    for n in docker("network", "ls", "-q", "--no-trunc", "--filter", "label=com.docker.compose.project").split():
        info = json.loads(docker("network", "inspect", n) or "[{}]")[0]
        if not info.get("Containers") and created_after(info.get("Created", ""), since):
            if subprocess.run(["docker", "network", "rm", n], capture_output=True).returncode == 0:
                removed["networks"].append(info.get("Name", n))
    for v in docker("volume", "ls", "-q", "--filter", "dangling=true").split():
        info = json.loads(docker("volume", "inspect", v) or "[{}]")[0]
        labels = info.get("Labels") or {}
        attributable = "com.docker.volume.anonymous" in labels or "com.docker.compose.project" in labels
        if attributable and created_after(info.get("CreatedAt", ""), since):
            if subprocess.run(["docker", "volume", "rm", v], capture_output=True).returncode == 0:
                removed["volumes"].append(v)
    return removed


def image_ids() -> set[str]:
    return set(docker("images", "-aq", "--no-trunc").split())


def cleanup_images(before: set[str]) -> list[str]:
    """Remove the local images the run built or tagged, by tag.

    An image belongs to the run if its ID was not present when the run started and its repository
    is local (no registry host or namespace: `vsc-*`, `deacon-build`, `image-1`, `deacon_<project>-app`,
    ...). Images pulled from a registry are left alone; remove them by hand if disk is short.
    """
    removed = []
    for img in docker_json_lines("images", "--no-trunc", "--format", "{{json .}}"):
        repo, tag, iid = img.get("Repository"), img.get("Tag"), img.get("ID")
        if not repo or repo == "<none>" or "/" in repo or iid in before:
            continue
        ref = f"{repo}:{tag}"
        if subprocess.run(["docker", "rmi", ref], capture_output=True).returncode == 0:
            removed.append(ref)
    return removed


# --------------------------------------------------------------------------- run


def prepare_run_dir(ref: Path, side: str, run_dir: Path, a: argparse.Namespace) -> None:
    if run_dir.exists():
        shutil.rmtree(run_dir)
    run_dir.parent.mkdir(parents=True, exist_ok=True)
    # A real checkout (not a bare copy): with mountWorkspaceGitRoot on by default, both CLIs mount the git root.
    # The reference checkout may belong to another user than the one running the suite, and git honours
    # safe.directory only from global or system configuration.
    gitconfig = run_dir.parent / "gitconfig"
    gitconfig.write_text(f"[safe]\n\tdirectory = {ref}/.git\n\tdirectory = {ref}\n")
    env = dict(os.environ, GIT_CONFIG_GLOBAL=str(gitconfig))
    subprocess.run(["git", "clone", "-q", "--shared", str(ref), str(run_dir)], check=True, env=env)
    for name in ("node_modules", "dist"):
        (run_dir / name).symlink_to(ref / name)
    tgz = f"devcontainers-cli-{a.version}.tgz"
    if side == "reference":
        shutil.copy2(Path(a.real_tgz), run_dir / tgz)
    else:
        shutil.copy2(Path(a.shim_tgz), run_dir / tgz)
        shutil.copy2(Path(a.shim_dir) / "devcontainer.js", run_dir / "devcontainer.js")
        (run_dir / "deacon-bin.json").write_text(json.dumps({"deaconBin": a.deacon}))
    (run_dir / ".harness-docker-config").mkdir()
    (run_dir / ".harness-tmp").mkdir()


def run_one(file: str, titles: list[str], side: str, all_titles: int, a: argparse.Namespace) -> dict:
    out = Path(a.out)
    ref = Path(a.ref)
    s = slug(file)
    run_dir = out / "work" / side / s / "cli"
    prepare_run_dir(ref, side, run_dir, a)
    (out / side).mkdir(parents=True, exist_ok=True)
    result = out / side / f"{s}.json"
    logf = out / side / f"{s}.log"
    cmd = MOCHA + ["--exit", "--reporter", "json", "--reporter-option", f"output={result}"]
    if a.retries:
        cmd += ["--retries", str(a.retries)]
    if len(titles) < all_titles or a.grep:
        cmd += ["--grep", mocha_grep(titles)]
    cmd.append(file)
    env = {k: v for k, v in os.environ.items() if not k.startswith("DEACON_")}
    # Per-run Docker CLI config: `docker buildx create --use` in cli.build.test.ts switches the
    # current builder, which would otherwise leak into other lanes and other users of the daemon.
    env["DOCKER_CONFIG"] = str(run_dir / ".harness-docker-config")
    # Per-run temp folder: the suite and both CLIs write fixed names under os.tmpdir() (output.tar,
    # test-build-cache, vsch-template-temp, devcontainercli-<user>), which would leak across runs and users.
    env["TMPDIR"] = str(run_dir / ".harness-tmp")
    if side == "deacon":
        env["DEACON_BIN"] = a.deacon
    since = time.time()
    log(f"start  {side:9} {file} ({len(titles)} titles)")
    t0 = time.time()
    timed_out = False
    with open(logf, "w") as lf:
        lf.write("$ " + " ".join(cmd) + "\n")
        lf.flush()
        try:
            proc = subprocess.run(cmd, cwd=run_dir, env=env, stdout=lf, stderr=subprocess.STDOUT,
                                  timeout=a.timeout_min * 60)
            code = proc.returncode
        except subprocess.TimeoutExpired:
            code, timed_out = -1, True
    elapsed = time.time() - t0
    builders = cleanup_builders(run_dir / ".harness-docker-config")
    removed = cleanup_docker(run_dir.parent, since)
    removed["builders"] = builders
    summary = {"file": file, "side": side, "exit": code, "timedOut": timed_out, "seconds": round(elapsed),
               "cleanup": {k: len(v) for k, v in removed.items()}}
    if result.exists():
        try:
            stats = json.loads(result.read_text())["stats"]
            summary.update(passes=stats.get("passes"), failures=stats.get("failures"), pending=stats.get("pending"))
        except (ValueError, KeyError):
            summary["unparsable"] = True
    log(f"done   {side:9} {file}: {summary.get('passes')} pass / {summary.get('failures')} fail"
        f" in {round(elapsed)}s{' TIMEOUT' if timed_out else ''}; removed {summary['cleanup']}")
    if not a.keep:
        shutil.rmtree(run_dir.parent, ignore_errors=True)
    return summary


def cmd_run(a: argparse.Namespace) -> int:
    rows = load_classification(Path(a.classification))
    sel = selection(rows, a.file or [], a.grep)
    if not sel:
        print("nothing selected", file=sys.stderr)
        return 1
    totals = collections.Counter(r["file"] for r in rows)
    sides = SIDES if a.side == "both" else (a.side,)
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    since = time.time()
    images_before = image_ids()
    # Heaviest files first, so a lane is not left running one long file at the end.
    order = sorted(sel, key=lambda f: -len(sel[f]))
    picked = sum(1 for r in rows if r["class"] == "A" and r["file"] in sel and r["title"] in sel[r["file"]])
    log(f"{len(order)} files, {picked} class-A tests, sides {sides}, {a.jobs} lanes")

    def lane_task(file: str) -> list[dict]:
        # Both sides of one file run in the same lane, one after the other: the suite tags images with
        # fixed names, so the two sides of a file must never overlap.
        return [run_one(file, sel[file], side, totals[file], a) for side in sides]

    summaries: list[dict] = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=a.jobs) as ex:
        for res in ex.map(lane_task, order):
            summaries.extend(res)
    stray = cleanup_docker(None, since)
    log(f"removed {len(stray['containers'])} unlabelled containers the suite started")
    leftovers = cleanup_networks_and_volumes(since)
    log(f"removed {len(leftovers['networks'])} networks and {len(leftovers['volumes'])} volumes left behind")
    removed_images = cleanup_images(images_before) if not a.keep_images else []
    log(f"removed {len(removed_images)} images the run created")
    runs_file = out / "runs.json"
    previous = json.loads(runs_file.read_text()) if runs_file.exists() else []
    keyed = {(r["file"], r["side"]): r for r in previous}
    for r in summaries:
        keyed[(r["file"], r["side"])] = r
    runs_file.write_text(json.dumps(sorted(keyed.values(), key=lambda r: (r["file"], r["side"])), indent=2) + "\n")
    return 0


# --------------------------------------------------------------------------- report


def clip(message: str) -> str:
    """Keep the head and the tail of an assertion message: a failed CLI call puts the command line
    first and the reason (the result document, the build's last step) last."""
    return message if len(message) <= 8000 else message[:2000] + "\n[...]\n" + message[-6000:]


def error_summary(message: str) -> str:
    """One line that says why a test failed. mocha prints a failed CLI call as a JS object
    (`the object {` / `"error": "Error: Command failed: …"`), so skip lines that carry no reason
    and prefer the last `Error:` line, which is the CLI's own diagnostic."""
    text = message.replace("\\n", "\n")
    lines = [l.strip() for l in text.splitlines() if l.strip()]
    useful = [l for l in lines if l not in ("the object {", "}", "{") and not l.startswith("to ")]
    errors = [l for l in useful if "Error:" in l and "Command failed:" not in l]
    pick = errors[-1] if errors else (useful[0] if useful else "")
    return pick[:300].replace("`", "'")


def outcomes(path: Path) -> dict[str, list[dict]]:
    """fullTitle -> list of results in suite order (a title can repeat within a file)."""
    if not path.exists():
        return {}
    try:
        data = json.loads(path.read_text())
    except ValueError:
        return {}
    res: dict[str, list[dict]] = collections.defaultdict(list)
    failed = {t["fullTitle"] for t in data.get("failures", [])}
    for t in data.get("tests", []):
        if t.get("err") and t["err"].get("message"):
            state = "fail"
        elif t["fullTitle"] in failed and not t.get("duration"):
            state = "fail"
        elif t.get("pending") or "duration" not in t:
            state = "pending"
        else:
            state = "pass"
        res[t["fullTitle"]].append({"state": state, "error": clip((t.get("err") or {}).get("message", ""))})
    # A failing before/after hook is reported as a failure with a "hook" title and no test entry for the
    # tests it skipped; record it so a file whose `before('Install')` broke is not read as "not run".
    for f in data.get("failures", []):
        if '"before' in f["fullTitle"] or '"after' in f["fullTitle"]:
            res["<hook> " + f["fullTitle"]].append({"state": "fail", "error": clip((f.get("err") or {}).get("message", ""))})
    return res


VERDICTS = {
    ("pass", "pass"): "both-pass",
    ("pass", "fail"): "deacon-fails",
    ("fail", "pass"): "deacon-only-pass",
    ("fail", "fail"): "both-fail",
}


def cmd_report(a: argparse.Namespace) -> int:
    rows = load_classification(Path(a.classification))
    out = Path(a.out)
    per_side = {}
    for side in SIDES:
        per_side[side] = {}
        for p in sorted((out / side).glob("*.json")) if (out / side).exists() else []:
            per_side[side][p.stem] = outcomes(p)
    verdicts = []
    seen: collections.Counter = collections.Counter()
    for r in rows:
        if r["class"] != "A":
            continue
        s = slug(r["file"])
        idx = seen[(r["file"], r["title"])]
        seen[(r["file"], r["title"])] += 1
        state = {}
        err = {}
        for side in SIDES:
            if s not in per_side[side]:
                state[side] = "not-run"
                continue
            results = per_side[side][s].get(r["title"], [])
            if idx < len(results):
                state[side] = results[idx]["state"]
                err[side] = results[idx]["error"]
            else:
                hook_failed = any(k.startswith("<hook>") for k in per_side[side][s])
                state[side] = "fail" if hook_failed else "not-run"
                if hook_failed:
                    err[side] = next(v[0]["error"] for k, v in per_side[side][s].items() if k.startswith("<hook>"))
        v = VERDICTS.get((state["reference"], state["deacon"]))
        if v is None:
            v = "pending" if "pending" in state.values() else "not-run"
        verdicts.append({"file": r["file"], "title": r["title"], "verdict": v, "reference": state["reference"],
                         "deacon": state["deacon"], "referenceError": err.get("reference", ""),
                         "deaconError": err.get("deacon", "")})
    (out / "verdicts.json").write_text(json.dumps(verdicts, indent=2) + "\n")
    counts = collections.Counter(v["verdict"] for v in verdicts)
    cls = collections.Counter(r["class"] for r in rows)
    lines = [
        "# Reference CLI test suite against deacon",
        "",
        f"Generated {dt.datetime.now(dt.timezone.utc):%Y-%m-%d %H:%M} UTC from `{out}`.",
        "",
        f"Classification: {sum(cls.values())} tests; class A (in scope) {cls['A']}, class B (out of scope, not run) "
        f"{cls['B']}, class C (TypeScript internals, not applicable) {cls['C']}.",
        "",
        "| Verdict | Class-A tests |",
        "|---|---:|",
    ]
    for k in ("both-pass", "deacon-fails", "both-fail", "deacon-only-pass", "pending", "not-run"):
        lines.append(f"| {k} | {counts.get(k, 0)} |")
    lines += ["", "`deacon-fails` (reference passes, deacon fails) is an inconsistency. `both-fail` is environmental"
              " and is reported, not counted.", ""]
    by_file = collections.OrderedDict()
    for v in verdicts:
        by_file.setdefault(v["file"], collections.Counter())[v["verdict"]] += 1
    lines += ["## Per file", "", "| File | both-pass | deacon-fails | both-fail | deacon-only-pass | other |", "|---|---:|---:|---:|---:|---:|"]
    for f, c in by_file.items():
        other = sum(n for k, n in c.items() if k not in ("both-pass", "deacon-fails", "both-fail", "deacon-only-pass"))
        lines.append(f"| {f} | {c['both-pass']} | {c['deacon-fails']} | {c['both-fail']} | {c['deacon-only-pass']} | {other} |")
    for k, heading in (("deacon-fails", "deacon fails, reference passes"), ("deacon-only-pass", "deacon passes, reference fails"),
                       ("both-fail", "Both fail (environmental)"), ("pending", "Pending"), ("not-run", "Not run")):
        group = [v for v in verdicts if v["verdict"] == k]
        if not group:
            continue
        lines += ["", f"## {heading} ({len(group)})", ""]
        for v in group:
            lines.append(f"- `{v['file']}`: {v['title']}")
            for side in ("deacon", "reference"):
                if v[side] != "fail" or not v[f"{side}Error"].strip():
                    continue
                if k == "deacon-fails":
                    # The inconsistencies are few and are the work queue: show the whole
                    # (clipped) message, not a first line that is often just "the object {".
                    lines += [f"  - {side}: `{error_summary(v[f'{side}Error'])}`", "", "    ```", *("    " + l for l in v[f"{side}Error"].strip()[:3000].splitlines()), "    ```", ""]
                else:
                    lines.append(f"  - {side}: `{error_summary(v[f'{side}Error'])}`")
    (out / "report.md").write_text("\n".join(lines) + "\n")
    print("\n".join(lines[:16]))
    return 0


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("check")
    c.add_argument("--ref", required=True)
    c.add_argument("--classification", required=True)
    r = sub.add_parser("run")
    r.add_argument("--ref", required=True)
    r.add_argument("--classification", required=True)
    r.add_argument("--version", required=True)
    r.add_argument("--real-tgz", required=True)
    r.add_argument("--shim-tgz", required=True)
    r.add_argument("--shim-dir", required=True)
    r.add_argument("--deacon", default="")
    r.add_argument("--out", required=True)
    r.add_argument("--side", choices=("both",) + SIDES, default="both")
    r.add_argument("--file", action="append")
    r.add_argument("--grep")
    r.add_argument("--jobs", type=int, default=1)
    r.add_argument("--retries", type=int, default=1)
    r.add_argument("--timeout-min", type=int, default=90)
    r.add_argument("--keep", action="store_true")
    r.add_argument("--keep-images", action="store_true")
    rp = sub.add_parser("report")
    rp.add_argument("--classification", required=True)
    rp.add_argument("--out", required=True)
    a = p.parse_args()
    return {"check": cmd_check, "run": cmd_run, "report": cmd_report}[a.cmd](a)


if __name__ == "__main__":
    sys.exit(main())
