#!/usr/bin/env python3
"""Linux Gate 0: python3 scripts/gate0.py LECTURE.mp4 [--runs 7] [--out NEW_DIR].

Use a real A/V lecture with one AAC stream. Run on an idle, thermally stable
host with fixed power settings. Outputs include private audio and local paths.
The numerical checks do not establish absence of steady-state video decode;
inspect/profile the release path separately before accepting the gate.
"""

import argparse
import hashlib
import json
import os
import platform
import statistics
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
BASELINE = ROOT / "build/go-baseline"
GO = BASELINE / "lecturejet"
ORACLE = BASELINE / "gate0_oracle"
RUST = ROOT / "target/release/lecturejet"
STAGES = ("probe_us", "decode_us", "detector_us")
RATE = 48000


def save(path, data):
    path.write_text(json.dumps(data, indent=2) + "\n")


def sha256(path):
    h = hashlib.sha256()
    with path.open("rb") as f:
        for block in iter(lambda: f.read(1024 * 1024), b""):
            h.update(block)
    return h.hexdigest()


def snapshot():
    state = {"time_ns": time.time_ns(), "load": os.getloadavg()}
    for pattern in (
        "devices/system/cpu/cpu0/cpufreq/scaling_governor",
        "devices/system/cpu/cpu0/cpufreq/scaling_cur_freq",
        "devices/system/cpu/cpu0/cpufreq/energy_performance_preference",
        "class/thermal/thermal_zone*/temp",
        "class/power_supply/*/online",
    ):
        for path in sorted(Path("/sys").glob(pattern)):
            try:
                state[str(path)] = path.read_text().strip()
            except OSError:
                pass
    return state


def require_baseline(parser):
    for binary in (GO, ORACLE):
        if not binary.is_file() or not os.access(binary, os.X_OK):
            parser.error(
                f"missing executable {binary}; run scripts/build_go_baseline.sh"
            )


def host():
    versions = {}
    for cmd in (
        ["ffmpeg", "-version"],
        ["ffprobe", "-version"],
        ["go", "version"],
        ["go", "version", "-m", GO],
        ["rustc", "-Vv"],
        ["git", "--no-pager", "rev-parse", "HEAD"],
        ["ldd", GO],
        ["ldd", RUST],
    ):
        p = subprocess.run(cmd, check=False, capture_output=True, text=True, cwd=ROOT)
        versions[" ".join(map(str, cmd))] = (p.stdout + p.stderr).strip()
    return {
        "uname": platform.uname()._asdict(),
        "python": sys.version,
        "cpu": Path("/proc/cpuinfo").read_text().split("\n\n")[0],
        "affinity": sorted(os.sched_getaffinity(0)),
        "versions": versions,
        "cache": "sequential hashing, oracle and one warm-up each; no cache flush",
        "environment": {
            k: os.getenv(k)
            for k in ("GOMAXPROCS", "GOGC", "RUST_LOG", "RAYON_NUM_THREADS")
        },
    }


def run(prefix, argv):
    # Redirect to files so neither pipe backpressure nor output parsing is timed.
    argv = list(map(str, argv))
    with open(f"{prefix}.stdout", "wb") as out, open(f"{prefix}.stderr", "wb") as err:
        start = time.perf_counter_ns()
        with subprocess.Popen(
            argv, stdin=subprocess.DEVNULL, stdout=out, stderr=err, close_fds=False
        ) as child:
            _, status, usage = os.wait4(child.pid, 0)
            elapsed = time.perf_counter_ns() - start
            child.returncode = os.waitstatus_to_exitcode(status)
    record = {
        "argv": argv,
        "exit": child.returncode,
        "wall_ns": elapsed,
        "user_s": usage.ru_utime,
        "system_s": usage.ru_stime,
        "cpu_s": usage.ru_utime + usage.ru_stime,
        "peak_rss_kib": usage.ru_maxrss,
    }
    save(Path(f"{prefix}.json"), record)
    if child.returncode:
        raise ValueError(f"{argv[0]} exited {child.returncode}; see {prefix}.stderr")
    return record


def probe(folder, path):
    run(
        folder / "probe",
        [
            "ffprobe",
            "-v",
            "error",
            "-show_entries",
            "format=duration,format_name:stream=index,codec_type,codec_name,sample_rate,channels,start_time,duration:stream_disposition=attached_pic",
            "-of",
            "json",
            path,
        ],
    )
    info = json.loads((folder / "probe.stdout").read_text())
    audio = [s for s in info["streams"] if s["codec_type"] == "audio"]
    # Go uses av_find_best_stream but does not export its index.
    if len(audio) != 1:
        raise ValueError(
            f"{path}: need exactly one audio stream to verify Go selection"
        )
    video = any(
        s["codec_type"] == "video" and not s["disposition"]["attached_pic"]
        for s in info["streams"]
    )
    return {
        "path": str(path),
        "sha256": sha256(path),
        "duration_s": float(info["format"]["duration"]),
        "video": video,
        "audio": audio[0],
    }


def fixtures(out, lecture):
    (out / "lecture").mkdir()
    source = probe(out / "lecture", lecture)
    if not source["video"] or source["audio"]["codec_name"] != "aac":
        raise ValueError("expected a real video lecture with AAC audio")
    cases = {"lecture": source}
    for name, filename, options in (
        ("copy", "audio.m4a", ["-c:a", "copy"]),
        ("aac44100", "audio.m4a", ["-c:a", "aac", "-ar", "44100", "-b:a", "128k"]),
        ("opus", "audio.webm", ["-c:a", "libopus", "-ar", "48000", "-b:a", "96k"]),
    ):
        folder = out / name
        folder.mkdir()
        path = folder / filename
        run(
            folder / "generate",
            [
                "ffmpeg",
                "-nostdin",
                "-v",
                "error",
                "-n",
                "-i",
                lecture,
                "-map",
                f"0:{source['audio']['index']}",
                "-map_metadata",
                "-1",
                "-map_chapters",
                "-1",
                *options,
                path,
            ],
        )
        cases[name] = probe(folder, path)
    return cases


def rust_output(path, dump=False):
    fields, cuts = {}, []
    with path.open() as f:
        for line in f:
            tokens = line.split()
            if dump and tokens[:1] == ["cut"]:
                _, start, end = tokens
                cuts.append([int(start), int(end)])
                continue
            for token in tokens:
                key, value = token.split("=", 1)
                if key in fields:
                    raise ValueError(f"{path}: duplicate {key}")
                fields[key] = value
    for key in ("samples", "removed", "cuts", "stream", *STAGES):
        if not fields.get(key, "").isdigit() or not fields[key].isascii():
            raise ValueError(f"{path}: missing or invalid {key}")
        fields[key] = int(fields[key])
    if not fields.get("decoder"):
        raise ValueError(f"{path}: missing decoder")
    return fields, cuts


def differences(expected, actual):
    first = next(
        (i for i, pair in enumerate(zip(expected, actual)) if pair[0] != pair[1]),
        min(len(expected), len(actual)),
    )
    if first == len(expected) == len(actual):
        return None
    return {
        "first_index": first,
        "global": expected[first : first + 1],
        "other": actual[first : first + 1],
        "count_delta": len(actual) - len(expected),
    }


def benchmark(folder, case, oracle, rounds):
    path = case["path"]
    run(folder / "oracle", [oracle, path])
    ref = json.loads((folder / "oracle.stdout").read_text())
    run(folder / "dump", [RUST, "analyze", path, "--dump-cuts"])
    dump, cuts = rust_output(folder / "dump.stdout", dump=True)
    global_cuts = ref["global"]["cuts"]
    expected = {
        "samples": ref["samples"],
        "removed": ref["global"]["removed"],
        "cuts": len(global_cuts),
        "stream": case["audio"]["index"],
        "decoder": dump["decoder"],
    }
    errors = []
    codec = case["audio"]["codec_name"]
    if dump["decoder"] != codec and (codec, dump["decoder"]) != ("opus", "libopus"):
        errors.append(f"unexpected {codec} decoder: {dump['decoder']}")
    diff = differences(global_cuts, cuts)
    if diff:
        errors.append({"rust_cut_difference": diff})

    def check(label, fields):
        for key, value in expected.items():
            if fields[key] != value:
                errors.append(f"{label}: {key}={fields[key]}, expected {value}")

    check("dump", dump)
    seconds = ref["samples"] / RATE
    report = {
        "observed_s": seconds,
        "reference": expected,
        "silence": ref["silence"],
        "original_go": {
            "cuts": len(ref["original"]["cuts"]),
            "removed": ref["original"]["removed"],
            "difference": differences(global_cuts, ref["original"]["cuts"]),
        },
        "errors": errors,
        "before": snapshot(),
        "runs": [],
    }
    measure(report, folder, path, rounds)
    for record in report["runs"]:
        if record["engine"] == "rust":
            check(f"{record['round']:02d}-rust", record["rust"])
    return report


def measure(report, folder, path, rounds, *flags):
    seconds = report["observed_s"]
    order = [("go", GO), ("rust", RUST)]
    for i in range(rounds + 1):
        # One warm-up per executable, then AB, BA, AB, ... measured pairs.
        for name, binary in order if i == 0 or i % 2 else reversed(order):
            label = f"{i:02d}-{name}"
            record = run(folder / label, [binary, "analyze", path, *flags])
            record.update(
                engine=name,
                round=i,
                warmup=i == 0,
                realtime_x=seconds * 1e9 / record["wall_ns"],
            )
            if name == "rust":
                fields, _ = rust_output(folder / f"{label}.stdout")
                record["rust"] = fields
            report["runs"].append(record)
    report["after"] = snapshot()
    medians = {}
    for name, _ in order:
        rows = [r for r in report["runs"] if r["engine"] == name and not r["warmup"]]
        medians[name] = {
            k: statistics.median(r[k] for r in rows)
            for k in ("wall_ns", "cpu_s", "peak_rss_kib", "realtime_x")
        }
        if name == "rust":
            medians[name].update(
                {k: statistics.median(r["rust"][k] for r in rows) for k in STAGES}
            )
    report["median"] = medians
    report["rust_over_go"] = medians["rust"]["wall_ns"] / medians["go"]["wall_ns"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("lecture", type=Path, help="source for the extra controls")
    parser.add_argument("additional", nargs="*", type=Path, help="other real lectures")
    parser.add_argument(
        "--runs", type=int, default=7, help="measured pairs per input (minimum 7)"
    )
    parser.add_argument(
        "--out",
        type=Path,
        default=ROOT / "build" / time.strftime("gate0-%Y%m%d-%H%M%S"),
    )
    args = parser.parse_args()
    if sys.platform != "linux" or args.runs < 7:
        parser.error("requires Linux and at least seven measured pairs")
    if not all(p.is_file() for p in [args.lecture, *args.additional]):
        parser.error("supply a local lecture file")
    require_baseline(parser)
    if not RUST.is_file() or not os.access(RUST, os.X_OK):
        parser.error(f"build the executable first: {RUST}")
    out = args.out.absolute()
    out.mkdir(mode=0o700, parents=True, exist_ok=False)
    print(f"Evidence: {out}", flush=True)

    artifacts = {
        str(p): sha256(p)
        for p in (
            GO,
            RUST,
            ORACLE,
            ROOT / "Cargo.lock",
            Path(__file__).resolve(),
        )
    }
    report = {
        "host": host(),
        "artifacts_sha256": artifacts,
        "pairs": args.runs,
        "fixtures": fixtures(out, args.lecture.resolve()),
        "results": {},
        "manual_checks": "Verify release builds/settings and profile for steady-state video decode. "
        "Rust stage counters are self-reported; Go progress is included in total time.",
    }
    for i, path in enumerate(args.additional, 2):
        name = f"lecture{i}"
        (out / name).mkdir()
        case = probe(out / name, path.resolve())
        if not case["video"] or case["audio"]["codec_name"] != "aac":
            parser.error("expected a video lecture with AAC audio")
        report["fixtures"][name] = case
    results = report["results"]
    save(out / "report.json", report)
    for name, case in report["fixtures"].items():
        print(f"{name}: {case['duration_s']:.3f}s source", flush=True)
        result = benchmark(out / name, case, ORACLE, args.runs)
        results[name] = result
        save(out / "report.json", report)
        for engine, row in result["median"].items():
            print(
                f"  {engine}: {row['wall_ns'] / 1e9:.6f}s wall, {row['cpu_s']:.6f}s CPU, "
                f"{row['peak_rss_kib']} KiB peak RSS, {row['realtime_x']:.2f}x"
            )
        print(
            f"  Rust/Go {result['rust_over_go']:.3f}; original Go: {result['original_go']}"
        )
        if result["errors"]:
            print("  mismatch:", result["errors"][0])
    report["av_over_copy_wall"] = {
        k: results["lecture"]["median"][k]["wall_ns"]
        / results["copy"]["median"][k]["wall_ns"]
        for k in ("go", "rust")
    }
    report["unchanged"] = all(
        sha256(Path(p)) == h for p, h in artifacts.items()
    ) and all(
        sha256(Path(c["path"])) == c["sha256"] for c in report["fixtures"].values()
    )
    report["within_budget"] = all(
        r["rust_over_go"] <= 1.10
        for name, r in results.items()
        if name.startswith("lecture")
    )
    report["copy_matches"] = (
        all(
            results["lecture"]["reference"][k] == results["copy"]["reference"][k]
            for k in ("samples", "removed", "cuts")
        )
        and json.loads((out / "lecture/oracle.stdout").read_text())["global"]
        == json.loads((out / "copy/oracle.stdout").read_text())["global"]
    )
    ok = (
        report["unchanged"]
        and report["within_budget"]
        and report["copy_matches"]
        and not any(r["errors"] for r in results.values())
    )
    report["numerical_checks_passed"] = ok
    save(out / "report.json", report)
    print("Numerical checks:", "PASS (manual checks still required)" if ok else "FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, subprocess.CalledProcessError) as exc:
        sys.exit(f"gate0: {exc}")
