#!/usr/bin/env python3
"""Repeatable deacon-vs-reference-CLI benchmark (readiness task 32, spec 025).

Measures the same operations with deacon and the pinned reference CLI
(`@devcontainers/cli`) on the same host, runtime, configuration and network,
and records every raw sample. It never prints a single "N times faster"
number: each scenario is reported on its own, with its spread and failures.

Standard library only, so it runs anywhere Python 3.9+ and Docker run.

    python3 scripts/bench/bench.py \
        --deacon target/release/deacon \
        --reference "$(command -v devcontainer)" \
        --out bench-results.json --markdown bench-results.md

Scenarios (each CLI gets its OWN copy of every fixture workspace, so neither
ever finds the other's container):

  version            `--version`                              no runtime
  help               `--help`                                 no runtime
  read-config        `read-configuration --workspace-folder`  no runtime
  up-cold            `up`, container removed first, image cached
  up-warm            `up` against the running container
  exec               `exec … echo ok` in the running container
  build-cached       `build`, every layer already in the build cache

Per sample it records wall time, exit status, the peak RSS of the CLI's own
process (sampled `VmHWM`, Linux) and the peak RSS of the whole process tree it
waited for (`ru_maxrss` from `wait4`, which includes the `docker` CLI
processes both tools spawn). The order of the two CLIs is randomized for
every sample round.
"""

from __future__ import annotations

import argparse
import json
import os
import platform
import random
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
FIXTURES = HERE / "fixtures"

RUNTIME_SCENARIOS = {"up-cold", "up-warm", "exec", "build-cached"}
ALL_SCENARIOS = ["version", "help", "read-config", "up-cold", "up-warm", "exec", "build-cached"]


def run_measured(argv, env=None, timeout=900):
    """Run argv, returning wall seconds, exit code, stdout, and peak RSS figures (KiB)."""
    start = time.perf_counter()
    proc = subprocess.Popen(argv, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env)
    status_path = f"/proc/{proc.pid}/status"
    hwm_kib = None
    rusage = None
    status = None
    # Poll without reaping, so the main process's own high-water mark can be read
    # until it exits; wait4 then reaps it and reports the tree's maximum RSS.
    out_chunks = []
    err_chunks = []
    deadline = start + timeout
    os.set_blocking(proc.stdout.fileno(), False)
    os.set_blocking(proc.stderr.fileno(), False)
    while True:
        for stream, sink in ((proc.stdout, out_chunks), (proc.stderr, err_chunks)):
            try:
                chunk = stream.read()
            except (BlockingIOError, ValueError):
                chunk = None
            if chunk:
                sink.append(chunk)
        try:
            with open(status_path, encoding="utf-8") as fh:
                for line in fh:
                    if line.startswith("VmHWM:"):
                        hwm_kib = int(line.split()[1])
                        break
        except (OSError, ValueError):
            pass
        pid, status, rusage = os.wait4(proc.pid, os.WNOHANG)
        if pid != 0:
            break
        if time.perf_counter() > deadline:
            proc.kill()
            pid, status, rusage = os.wait4(proc.pid, 0)
            status = None
            break
        time.sleep(0.001)
    wall = time.perf_counter() - start
    for stream, sink in ((proc.stdout, out_chunks), (proc.stderr, err_chunks)):
        os.set_blocking(stream.fileno(), True)
        rest = stream.read()
        if rest:
            sink.append(rest)
    proc.returncode = os.waitstatus_to_exitcode(status) if status is not None else -9
    return {
        "wall_s": wall,
        "exit": proc.returncode,
        "main_peak_rss_kib": hwm_kib,
        "tree_peak_rss_kib": rusage.ru_maxrss if rusage else None,
        "stdout": b"".join(out_chunks).decode("utf-8", "replace"),
        "stderr_tail": b"".join(err_chunks).decode("utf-8", "replace")[-2000:],
    }


def docker(*args, check=False):
    return subprocess.run(["docker", *args], capture_output=True, text=True, check=check)


def containers_for(workspace: Path):
    out = docker("ps", "-aq", "--filter", f"label=devcontainer.local_folder={workspace}").stdout
    return [line for line in out.split() if line]


def remove_containers(workspace: Path):
    ids = containers_for(workspace)
    if ids:
        docker("rm", "-f", *ids)


class Cli:
    def __init__(self, name, binary, workdir: Path):
        self.name = name
        self.binary = binary
        self.image_ws = workdir / name / "image"
        self.build_ws = workdir / name / "dockerfile"
        shutil.copytree(FIXTURES / "image", self.image_ws)
        shutil.copytree(FIXTURES / "dockerfile", self.build_ws)
        self.image_tag = f"deacon-bench-{name}:cached"

    def argv(self, scenario):
        b = [self.binary]
        if scenario == "version":
            return b + ["--version"]
        if scenario == "help":
            return b + ["--help"]
        if scenario == "read-config":
            return b + ["read-configuration", "--workspace-folder", str(self.image_ws)]
        if scenario in ("up-cold", "up-warm"):
            return b + ["up", "--workspace-folder", str(self.image_ws)]
        if scenario == "exec":
            return b + ["exec", "--workspace-folder", str(self.image_ws), "echo", "ok"]
        if scenario == "build-cached":
            return b + ["build", "--workspace-folder", str(self.build_ws), "--image-name", self.image_tag]
        raise ValueError(scenario)

    def prepare(self, scenario):
        """Untimed precondition for one sample."""
        if scenario == "up-cold":
            remove_containers(self.image_ws)

    def check(self, scenario, result):
        """Correctness of one sample: the operation did what it is for."""
        if result["exit"] != 0:
            return f"exit {result['exit']}"
        if scenario == "read-config":
            try:
                doc = json.loads(result["stdout"])
                image = doc["configuration"]["image"]
            except (ValueError, KeyError, TypeError) as err:
                return f"unparseable read-configuration output: {err}"
            if image != "alpine:3.20":
                return f"configuration.image was {image!r}"
        if scenario in ("up-cold", "up-warm") and not containers_for(self.image_ws):
            return "no container for the workspace after up"
        if scenario == "exec" and result["stdout"].strip() != "ok":
            return f"exec printed {result['stdout'].strip()!r}"
        return None

    def cleanup(self):
        remove_containers(self.image_ws)
        remove_containers(self.build_ws)
        docker("rmi", "-f", self.image_tag)


def summarize(samples):
    ok = [s for s in samples if s["error"] is None]
    walls = sorted(s["wall_s"] for s in ok)
    out = {"samples": len(samples), "failed": len(samples) - len(ok)}
    if walls:
        q = statistics.quantiles(walls, n=4) if len(walls) >= 2 else [walls[0]] * 3
        out.update(
            median_s=statistics.median(walls),
            p25_s=q[0],
            p75_s=q[2],
            min_s=walls[0],
            max_s=walls[-1],
            stdev_s=statistics.stdev(walls) if len(walls) >= 2 else 0.0,
        )
        for key in ("main_peak_rss_kib", "tree_peak_rss_kib"):
            vals = [s[key] for s in ok if s[key] is not None]
            if vals:
                out[f"{key}_max"] = max(vals)
                out[f"{key}_median"] = statistics.median(vals)
    return out


def dir_size(path: Path):
    total = 0
    for root, _dirs, files in os.walk(path):
        for f in files:
            fp = os.path.join(root, f)
            if not os.path.islink(fp):
                total += os.path.getsize(fp)
    return total


def capture(cmd):
    try:
        return subprocess.run(cmd, capture_output=True, text=True, timeout=60).stdout.strip()
    except (OSError, subprocess.TimeoutExpired):
        return None


def environment(deacon, reference):
    cpu = None
    try:
        for line in Path("/proc/cpuinfo").read_text().splitlines():
            if line.startswith("model name"):
                cpu = line.split(":", 1)[1].strip()
                break
    except OSError:
        pass
    mem = None
    try:
        for line in Path("/proc/meminfo").read_text().splitlines():
            if line.startswith("MemTotal"):
                mem = line.split(":", 1)[1].strip()
    except OSError:
        pass
    node = shutil.which("node")
    ref_real = Path(reference).resolve()
    pkg = next((p for p in ref_real.parents if (p / "package.json").exists() and p.name == "cli"), None)
    return {
        "date_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "kernel": platform.platform(),
        "cpu": cpu,
        "cpus": os.cpu_count(),
        "memory": mem,
        "python": platform.python_version(),
        "docker_server": capture(["docker", "version", "--format", "{{.Server.Version}}"]),
        "docker_client": capture(["docker", "version", "--format", "{{.Client.Version}}"]),
        "deacon_version": capture([deacon, "--version"]),
        "deacon_binary": str(Path(deacon).resolve()),
        "deacon_commit": capture(["git", "-C", str(HERE), "rev-parse", "HEAD"]),
        "reference_version": capture([reference, "--version"]),
        "node_version": capture([node, "--version"]) if node else None,
        "footprint": {
            "deacon_binary_bytes": os.path.getsize(deacon),
            "reference_package_dir": str(pkg) if pkg else None,
            "reference_package_bytes": dir_size(pkg) if pkg else None,
            "node_binary": str(Path(node).resolve()) if node else None,
            "node_binary_bytes": os.path.getsize(Path(node).resolve()) if node else None,
        },
    }


def markdown(results):
    env = results["environment"]
    fp = env["footprint"]
    lines = [
        f"# Benchmark run {env['date_utc']}",
        "",
        f"- deacon: `{env['deacon_version']}` (commit `{(env['deacon_commit'] or '')[:12]}`)",
        f"- reference: `@devcontainers/cli {env['reference_version']}` on Node `{env['node_version']}`",
        f"- host: {env['cpu']}, {env['cpus']} CPUs, {env['memory']}; `{env['kernel']}`",
        f"- Docker: server {env['docker_server']}, client {env['docker_client']}",
        f"- samples per scenario: {results['config']['samples']} (+{results['config']['warmup']} untimed warmup), CLI order randomized per round",
        "",
        "Wall time is the median with its interquartile range. Peak RSS is the CLI's own",
        "process (`VmHWM`, sampled) and the whole waited process tree (`ru_maxrss`), the",
        "latter including the `docker` CLI processes each tool spawns. A failed sample is",
        "counted and excluded from the statistics, never retried silently.",
        "",
        "| Scenario | CLI | Median (s) | IQR (s) | Min–max (s) | Own peak RSS (MiB) | Tree peak RSS (MiB) | Failed |",
        "|---|---|---|---|---|---|---|---|",
    ]

    def mib(v):
        return f"{v / 1024:.1f}" if v is not None else "n/a"

    for scenario, per_cli in results["summary"].items():
        for cli, s in per_cli.items():
            if "median_s" not in s:
                lines.append(f"| {scenario} | {cli} | — | — | — | — | — | {s['failed']}/{s['samples']} |")
                continue
            lines.append(
                f"| {scenario} | {cli} | {s['median_s']:.3f} | {s['p25_s']:.3f}–{s['p75_s']:.3f} "
                f"| {s['min_s']:.3f}–{s['max_s']:.3f} | {mib(s.get('main_peak_rss_kib_max'))} "
                f"| {mib(s.get('tree_peak_rss_kib_max'))} | {s['failed']}/{s['samples']} |"
            )
    lines += [
        "",
        "## Installed footprint",
        "",
        f"- deacon: a single self-contained binary, {fp['deacon_binary_bytes'] / 1048576:.1f} MiB "
        f"(the binary measured, `{env['deacon_binary']}`; release archives differ by target).",
    ]
    if fp.get("reference_package_bytes") is not None:
        lines.append(
            f"- reference: the npm package directory, {fp['reference_package_bytes'] / 1048576:.1f} MiB, "
            f"plus a Node runtime it requires ({fp['node_binary_bytes'] / 1048576:.1f} MiB for the `node` "
            "binary alone; a system that already has Node pays only the package)."
        )
    failures = results.get("failures") or []
    if failures:
        lines += ["", "## Failed samples", ""]
        for f in failures:
            lines.append(f"- {f['scenario']} / {f['cli']} / sample {f['sample']}: {f['error']}")
    return "\n".join(lines) + "\n"


def render(json_path, md_path):
    """Re-render the markdown summary of a recorded run without re-measuring."""
    results = json.loads(Path(json_path).read_text(encoding="utf-8"))
    Path(md_path).write_text(markdown(results), encoding="utf-8")


def main():
    if len(sys.argv) == 4 and sys.argv[1] == "--render":
        render(sys.argv[2], sys.argv[3])
        return 0
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--deacon", required=True)
    ap.add_argument("--reference", required=True, help="path to the reference CLI's `devcontainer`")
    ap.add_argument("--samples", type=int, default=10)
    ap.add_argument("--runtime-samples", type=int, default=5, help="samples for scenarios that start containers or build")
    ap.add_argument("--warmup", type=int, default=1)
    ap.add_argument("--scenarios", nargs="*", default=ALL_SCENARIOS, choices=ALL_SCENARIOS)
    ap.add_argument("--seed", type=int, default=None, help="seed for the CLI-order shuffle")
    ap.add_argument("--out", required=True)
    ap.add_argument("--markdown")
    args = ap.parse_args()

    seed = args.seed if args.seed is not None else random.randrange(1 << 30)
    rng = random.Random(seed)
    workdir = Path(tempfile.mkdtemp(prefix="deacon-bench-"))
    clis = [Cli("deacon", args.deacon, workdir), Cli("reference", args.reference, workdir)]
    env = dict(os.environ)
    # Neither tool should prompt; deacon's trust gate is opt-in and these fixtures
    # carry no host-side hook, so nothing here needs a trust decision.
    env["DEACON_NO_PROMPT"] = "1"
    results = {
        "config": {"samples": args.samples, "runtime_samples": args.runtime_samples, "warmup": args.warmup, "seed": seed},
        "environment": environment(args.deacon, args.reference),
        "raw": {},
        "summary": {},
        "failures": [],
    }
    try:
        for scenario in args.scenarios:
            n = args.runtime_samples if scenario in RUNTIME_SCENARIOS else args.samples
            # Containers and images a scenario needs exist before its first timed sample.
            if scenario in ("up-warm", "exec"):
                for cli in clis:
                    run_measured(cli.argv("up-warm"), env=env)
            raw = {cli.name: [] for cli in clis}
            for i in range(args.warmup + n):
                order = clis[:]
                rng.shuffle(order)
                for cli in order:
                    cli.prepare(scenario)
                    r = run_measured(cli.argv(scenario), env=env)
                    err = cli.check(scenario, r)
                    if i < args.warmup:
                        continue
                    sample = {k: r[k] for k in ("wall_s", "exit", "main_peak_rss_kib", "tree_peak_rss_kib")}
                    sample["error"] = err
                    raw[cli.name].append(sample)
                    if err:
                        results["failures"].append(
                            {"scenario": scenario, "cli": cli.name, "sample": i - args.warmup, "error": err, "stderr_tail": r["stderr_tail"]}
                        )
            results["raw"][scenario] = raw
            results["summary"][scenario] = {name: summarize(s) for name, s in raw.items()}
            print(f"{scenario}: " + ", ".join(
                f"{name} median {s.get('median_s', float('nan')):.3f}s ({s['failed']} failed)"
                for name, s in results["summary"][scenario].items()), file=sys.stderr)
    finally:
        for cli in clis:
            cli.cleanup()
        shutil.rmtree(workdir, ignore_errors=True)

    Path(args.out).write_text(json.dumps(results, indent=2) + "\n", encoding="utf-8")
    if args.markdown:
        Path(args.markdown).write_text(markdown(results), encoding="utf-8")
    return 1 if results["failures"] else 0


if __name__ == "__main__":
    sys.exit(main())
