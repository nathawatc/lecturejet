#!/usr/bin/env python3
"""Private Linux VAAPI render differential, not a production media backend.

From the repo root, on an idle host with both release artifacts and Go available:
  python3 scripts/render_bench.py FILE --vaapi-device PATH --video-codec hevc --out NEW
Repeat with separate directories for --rnnoise and --no-cut. For lectures with
silence, --no-cut --tone-control explicitly replaces audio in a temporary copy
with a continuous tone; this is a video throughput control, NOT speech evidence.
Without --tone-control the file is always used as-is. Use aligned, zero-start
A/V lectures with one video and one AAC track. Budget disk for one render plus
any control. Logs contain private paths/metadata; only scratch media is deleted.

Go's 8192-sample read boundaries differ from Rust's global windows (gate0.md).
Normal runs characterize different edits, never a speedup qualification. Even
no-cut timing needs review of size, fidelity, backend logs and native profiles:
ffprobe cannot prove encoder knobs, GPU residency or speech preservation.
"""

import argparse
import bisect
import json
import math
import os
import re
import statistics
import subprocess
import sys
import tempfile
from pathlib import Path

sys.dont_write_bytecode = True
if __package__:
    from . import gate0 as g
else:
    import gate0 as g

ENGINES = ("go", "rust")
RATE = g.RATE
PROFILE = {
    "expected_not_measured": "VAAPI NV12 CQP 28, refs 1, B 0, GOP 4s, async 4; native AAC 96 kb/s mono 48 kHz",
    "detector": "-38 dBFS, 10 ms, min 450 ms, margin 150 ms",
    "progress": "Go non-TTY; Rust off",
    "decode": "native, one requested thread; Go tries VAAPI then software, Rust may upload. Not verified equivalent.",
    "windows": "Go restarts every 8192 samples; Rust continuous",
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def command(args, engine, source, dest):
    common = [
        source,
        dest,
        "--vaapi-device",
        args.vaapi_device,
        "--video-codec",
        args.video_codec,
    ]
    if args.hevc_tag:
        common += ["--hevc-tag", args.hevc_tag]
    if args.rnnoise:
        common.append("--rnnoise")
    if engine == "go":
        return [
            g.GO,
            *common,
            "--non-interactive",
            "--mono",
            "--threads",
            "1",
            "--threshold",
            "-38",
            "--min-silence",
            "450",
            "--margin",
            "150",
            "--rnnoise-strength",
            "100",
        ]
    return [g.RUST, "render", *common, "--hardware", "require", "--progress", "off"]


def inspect(prefix, argv):
    g.run(prefix, argv)
    require(
        not Path(f"{prefix}.stderr").stat().st_size,
        f"inspection errors: {prefix}.stderr",
    )
    return Path(f"{prefix}.stdout")


def probe(prefix, path):
    raw = inspect(
        prefix,
        [
            "ffprobe",
            "-v",
            "error",
            "-count_packets",
            "-count_frames",
            "-show_streams",
            "-show_format",
            "-of",
            "json",
            path,
        ],
    )
    info = json.loads(raw.read_text())
    result = {
        "bytes": path.stat().st_size,
        "duration_s": float(info["format"]["duration"]),
    }
    # Go probes the longest stream, not just the selected audio track.
    result["probe_s"] = max(
        [result["duration_s"], *(float(s.get("duration", 0)) for s in info["streams"])]
    )
    for kind in ("video", "audio"):
        tracks = [s for s in info["streams"] if s["codec_type"] == kind]
        require(len(tracks) == 1, f"{path}: need exactly one {kind} stream")
        track = result[kind] = tracks[0]
        for key in ("nb_read_frames", "nb_read_packets", "duration"):
            require(0 < float(track[key]) < math.inf, f"{path}: invalid {kind} {key}")
        require(float(track["start_time"]) == 0, f"{path}: nonzero {kind} start")
    require(not result["video"]["disposition"]["attached_pic"], "attached picture")
    require(result["audio"]["codec_name"] == "aac", "expected native AAC workload")
    return result


def analyze(args, source, audio):
    out = args.out
    oracle = g.ORACLE
    # --listen sends denoised PCM to stdout and JSON to stderr. Never store PCM.
    cmd = [str(oracle), str(source)] + (["--listen"] if args.rnnoise else [])
    g.save(out / "oracle-argv.json", cmd)
    with (
        (out / "oracle.stdout").open("wb") as stdout,
        (out / "oracle.stderr").open("wb") as stderr,
    ):
        subprocess.run(
            cmd,
            check=True,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL if args.rnnoise else stdout,
            stderr=stderr,
        )
    go = json.loads(
        (out / ("oracle.stderr" if args.rnnoise else "oracle.stdout")).read_text()
    )
    flags = ["--rnnoise"] if args.rnnoise else []
    g.run(out / "analysis", [g.RUST, "analyze", source, "--dump-cuts", *flags])
    rust, cuts = g.rust_output(out / "analysis.stdout", dump=True)
    require(
        rust["stream"] == audio["index"]
        and rust["decoder"] == "aac"
        and int(rust["origin_pts"]) == 0,
        "unexpected Rust stream/decoder/origin",
    )
    require(
        rust["rnnoise"] == ("nnnoiseless-0.5.2" if args.rnnoise else "off"),
        "unexpected Rust model",
    )
    require(rust["cuts"] == len(cuts), "incomplete Rust cut dump")
    samples = go["samples"]
    require(samples == rust["samples"] > 0, "different observed audio extents")
    plans = {"go": go["original"], "rust": {"cuts": cuts, "removed": rust["removed"]}}
    for engine, plan in plans.items():
        end = removed = 0
        for a, b in plan["cuts"]:
            require(end <= a < b <= samples, f"invalid {engine} cuts")
            removed += b - a
            end = b
        require(
            removed == plan["removed"] < samples, f"invalid {engine} removed extent"
        )
        require(
            not args.no_cut or not removed,
            f"--no-cut: {engine} removed {removed} samples",
        )
    return samples, plans


def timestamps(scratch, path, expected):
    # Stream frame metadata from disk; don't retain a per-frame Python list.
    raw = inspect(
        scratch / "pts",
        [
            "ffprobe",
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_frames",
            "-show_entries",
            "frame=best_effort_timestamp_time",
            "-of",
            "compact=p=0:nk=0",
            path,
        ],
    )
    previous = -1
    count = 0
    with raw.open() as lines:
        for line in lines:
            if not line.startswith("best_effort_timestamp_time="):
                continue
            pts = float(line.split("|", 1)[0].split("=", 1)[1])
            require(previous < pts < math.inf, f"{path}: non-increasing PTS")
            yield count, pts
            previous = pts
            count += 1
    require(count == int(expected), f"{path}: incomplete frame timestamps")


def mapper(cuts):
    edges = []
    removed = [0]
    for a, b in cuts:
        edges.extend((a, b))
        removed.append(removed[-1] + b - a)

    def project(seconds):
        i = bisect.bisect_right(edges, seconds * RATE)
        return None if i % 2 else seconds - removed[i // 2] / RATE

    return project


def references(scratch, source, video, samples, plans, no_cut):
    maps = {k: mapper(p["cuts"]) for k, p in plans.items()}
    duration = min(samples / RATE, float(video["duration"]))
    targets = [duration * f for f in (0.05, 0.25, 0.5, 0.75, 0.95)]
    best = {}
    with (scratch / "source-pts").open("w") as timeline:
        for n, t in timestamps(scratch, source, video["nb_read_frames"]):
            if no_cut:
                print(t, file=timeline)
            mapped = {k: fn(t) for k, fn in maps.items()}
            if t >= duration or None in mapped.values():
                continue
            for target in targets:
                if target not in best or abs(t - target) < abs(
                    best[target]["pts"] - target
                ):
                    best[target] = dict(index=n, pts=t, **mapped)
    require(best, "no common retained source frames")
    return list({r["index"]: r for r in best.values()}.values())


def align(scratch, path, video, refs, engine, no_cut):
    matches = []
    with (scratch / "source-pts").open() as timeline:
        for n, pts in timestamps(scratch, path, video["nb_read_frames"]):
            if no_cut:
                line = timeline.readline()
                require(
                    line and abs(float(line) - pts) <= 0.0001,
                    f"{path}: changed PTS at frame {n}",
                )
            if len(matches) < len(refs):
                target = refs[len(matches)][engine]
                if abs(pts - target) <= 0.0001:
                    matches.append({"index": n, "pts": pts})
        require(not timeline.readline(), f"{path}: missing source frames")
    require(
        len(matches) == len(refs),
        f"{path}: unmatched retained PTS ({matches} vs {refs})",
    )
    return matches


PIXELS = 320 * 180


def thumbnails(scratch, path, frames):
    select = "+".join(f"eq(n\\,{f['index']})" for f in frames)
    raw = inspect(
        scratch / "gray",
        [
            "ffmpeg",
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-noautorotate",
            "-i",
            path,
            "-map",
            "0:v:0",
            "-vf",
            f"select={select},scale=320:180:flags=area,format=gray",
            "-fps_mode",
            "passthrough",
            "-frames:v",
            str(len(frames)),
            "-f",
            "rawvideo",
            "pipe:1",
        ],
    )
    require(raw.stat().st_size == PIXELS * len(frames), "missing sampled frames")
    with raw.open("rb") as f:
        return [f.read(PIXELS) for _ in frames]


def quality(reference, actual, matches):
    for a, b, match in zip(reference, actual, matches, strict=True):
        errors = [abs(x - y) for x, y in zip(a, b, strict=True)]
        mse = statistics.mean(e * e for e in errors)
        match.update(
            mae=statistics.mean(errors),
            mse=mse,
            psnr_db=10 * math.log10(255**2 / mse) if mse else "infinite",
        )
    return statistics.mean(m["mae"] for m in matches)


def receipt(engine, stdout, plan, samples, frames, probe_s, args):
    text = stdout.read_text()
    kept = samples - plan["removed"]
    if engine == "rust":
        fields = dict(re.findall(r"(?:^|\s)(\w+)=(\S+)", text))
        expected = args.video_codec + "_vaapi"
        require(
            fields.get("video") == expected and fields.get("audio") == "aac",
            f"{stdout}: unexpected encoders",
        )
        require(
            fields.get("device") == str(args.vaapi_device), f"{stdout}: device mismatch"
        )
        require(
            fields.get("hardware") in ("resident", "upload"),
            f"{stdout}: missing hardware path or software fallback",
        )
        for key, value in (
            ("frames", frames),
            ("samples", kept),
            ("cuts", len(plan["cuts"])),
        ):
            require(
                fields.get(key) == str(value),
                f"{stdout}: expected {key}={value}",
            )
    else:
        total_ms = max(samples * 1000 // RATE, int(probe_s * 1000))
        removed_ms = plan["removed"] * 1000 // RATE
        for label, expected_ms in (
            ("Original", total_ms),
            ("Kept", total_ms - removed_ms),
            ("Removed", removed_ms),
        ):
            match = re.search(rf"{label}:\s+(\d+):(\d+):(\d+)\.(\d{{3}})", text)
            require(match, f"{stdout}: missing {label}")
            h, m, s, ms = map(int, match.groups())
            observed = ((h * 60 + m) * 60 + s) * 1000 + ms
            require(
                abs(observed - expected_ms)
                <= (0 if label == "Removed" and not removed_ms else 1),
                f"{stdout}: unexpected {label}",
            )


def measure(args, scratch, source, report):
    original = report["source"]
    samples, plans = analyze(args, source, original["audio"])
    refs = references(scratch, source, original["video"], samples, plans, args.no_cut)
    reference = thumbnails(scratch, source, refs)
    report.update(
        samples=samples,
        references=refs,
        plans=plans,
        quality="320x180 area grayscale vs same retained source frames, PTS tolerance 100 us",
    )
    dest = scratch / "render.mp4"
    for i in range(args.runs + 1):
        for engine in ENGINES if not i or i % 2 else reversed(ENGINES):
            prefix = args.out / f"{i:02d}-{engine}"
            before = g.snapshot()
            row = g.run(prefix, command(args, engine, source, dest))
            row.update(
                engine=engine, round=i, warmup=i == 0, before=before, after=g.snapshot()
            )
            report["runs"].append(row)
            media = probe(f"{prefix}-probe", dest)
            v, a = media["video"], media["audio"]
            frames = int(v["nb_read_frames"])
            wall = row["wall_ns"] / 1e9
            row.update(
                bytes=media["bytes"],
                video_s=float(v["duration"]),
                audio_s=float(a["duration"]),
                duration_s=media["duration_s"],
                frames=frames,
                audio_frames=int(a["nb_read_frames"]),
                video_packets=int(v["nb_read_packets"]),
                audio_packets=int(a["nb_read_packets"]),
                video_codec=v["codec_name"],
                video_tag=v["codec_tag_string"],
                pix_fmt=v["pix_fmt"],
                realtime_x=samples / RATE / wall,
                output_fps=frames / wall,
                wall_s=wall,
            )
            require(
                v["codec_name"] == args.video_codec
                and v["codec_tag_string"] == (args.hevc_tag or "avc1")
                and v["pix_fmt"] == "yuv420p"
                and not v["has_b_frames"]
                and all(v[k] == original["video"][k] for k in ("width", "height"))
                and a["channels"] == 1
                and int(a["sample_rate"]) == RATE,
                f"{prefix}: output profile mismatch",
            )
            plan = plans[engine]
            receipt(
                engine,
                Path(f"{prefix}.stdout"),
                plan,
                samples,
                frames,
                original["probe_s"],
                args,
            )
            if args.no_cut:
                video_s = float(original["video"]["duration"])
                require(
                    abs(row["video_s"] - video_s) <= video_s / frames + 0.0001,
                    f"{prefix}: video duration differs by more than one average frame",
                )
            require(
                abs(row["audio_s"] * RATE - (samples - plan["removed"])) <= 1025,
                f"{prefix}: audio duration differs by more than one AAC frame",
            )
            matches = align(scratch, dest, v, refs, engine, args.no_cut)
            row["quality"] = matches
            row["gray_mae"] = quality(
                reference, thumbnails(scratch, dest, matches), matches
            )
            dest.unlink()
            g.save(args.out / "report.json", report)
            print(prefix.name, f"{wall:.3f}s {frames} frames", flush=True)


def summarize(report):
    metrics = (
        "wall_s",
        "cpu_s",
        "peak_rss_kib",
        "realtime_x",
        "output_fps",
        "bytes",
        "frames",
        "audio_frames",
        "video_s",
        "audio_s",
        "duration_s",
        "gray_mae",
    )
    medians = {}
    for engine in ENGINES:
        rows = [r for r in report["runs"] if r["engine"] == engine and not r["warmup"]]
        medians[engine] = {k: statistics.median(r[k] for r in rows) for k in metrics}
    report["median"] = medians
    if report["no_cut"]:
        report["rust_over_go_wall"] = (
            medians["rust"]["wall_s"] / medians["go"]["wall_s"]
        )
    print(json.dumps(medians, indent=2))


def benchmark(args, scratch, report):
    help_text = inspect(
        args.out / "rust-help", [g.RUST, "render", "--help"]
    ).read_text()
    for flag in (
        "--hardware",
        "--vaapi-device",
        "--video-codec",
        "--progress",
        "--rnnoise",
        "--hevc-tag",
    ):
        require(
            flag in help_text, f"Rust release lacks {flag}; rebuild with VAAPI support"
        )
    dev = args.vaapi_device.stat().st_rdev
    sysfs = Path(f"/sys/dev/char/{os.major(dev)}:{os.minor(dev)}/device")
    report["drm"] = {
        "node": str(sysfs.resolve()),
        "driver": str((sysfs / "driver").resolve()),
    }
    report["host"] = g.host()
    report["host"]["cache"] = (
        "hash/probe/analysis, warm-up each, output inspection between runs; no flush"
    )
    report["host"]["environment"].update(
        {k: os.getenv(k) for k in ("LIBVA_DRIVER_NAME", "LIBVA_DRIVERS_PATH")}
    )
    source = args.input
    paths = (source, g.GO, g.ORACLE, g.RUST)
    report["sha256"] = {str(p): g.sha256(p) for p in paths}
    original = probe(args.out / "input", source)
    if args.tone_control:
        source = scratch / "control.mp4"
        original = tone_control(args, source, original)
        report["control_sha256"] = g.sha256(source)
    report["source"] = original
    measure(args, scratch, source, report)
    for p in paths:
        require(
            g.sha256(p) == report["sha256"][str(p)], f"changed during benchmark: {p}"
        )
    summarize(report)


def tone_control(args, source, original):
    duration = original["video"]["duration"]
    inspect(
        args.out / "tone",
        [
            "ffmpeg",
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-n",
            "-i",
            args.input,
            "-f",
            "lavfi",
            "-i",
            f"sine=frequency=440:sample_rate=48000:duration={duration}",
            "-map",
            "0:v:0",
            "-map",
            "1:a:0",
            "-c:v",
            "copy",
            "-c:a",
            "aac",
            "-b:a",
            "96k",
            source,
        ],
    )
    control = probe(args.out / "control", source)
    require(
        control["video"]["nb_read_frames"] == original["video"]["nb_read_frames"],
        "control lost video",
    )
    return control


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("input", type=Path)
    parser.add_argument(
        "--out", type=Path, required=True, help="new private evidence directory"
    )
    parser.add_argument("--vaapi-device", type=Path, required=True)
    parser.add_argument("--video-codec", choices=("hevc", "h264"), required=True)
    parser.add_argument(
        "--hevc-tag", choices=("hev1", "hvc1"), help="HEVC only; default hev1"
    )
    parser.add_argument("--rnnoise", action="store_true")
    parser.add_argument(
        "--no-cut",
        action="store_true",
        help="require zero cuts and matching frame timelines",
    )
    parser.add_argument(
        "--tone-control",
        action="store_true",
        help="explicit synthetic audio control; requires --no-cut",
    )
    parser.add_argument("--runs", type=int, default=7)
    args = parser.parse_args()
    g.require_baseline(parser)
    if args.runs < 7:
        parser.error("need at least seven measured pairs")
    if args.tone_control and not args.no_cut:
        parser.error("--tone-control requires --no-cut")
    if args.video_codec == "hevc":
        args.hevc_tag = args.hevc_tag or "hev1"
    elif args.hevc_tag:
        parser.error("--hevc-tag requires hevc")
    if not args.input.is_file() or not args.vaapi_device.is_char_device():
        parser.error("supply a local regular file and a VAAPI character device")
    args.input = args.input.resolve(strict=True)
    args.vaapi_device = args.vaapi_device.resolve(strict=True)
    args.out = args.out.absolute()
    args.out.mkdir(mode=0o700, parents=True, exist_ok=False)
    os.chdir(g.ROOT)
    report = {
        "status": "incomplete",
        "argv": sys.argv,
        "profile": PROFILE,
        "comparison": "verified only on completion: zero cuts and matching video PTS"
        if args.no_cut
        else "independent edits; do not interpret as same-work speedup",
        "measured_pairs_requested": args.runs,
        "runs": [],
        "device": str(args.vaapi_device),
        "codec": args.video_codec,
        "tag": args.hevc_tag,
        "no_cut": args.no_cut,
        "tone_control": args.tone_control,
        "models": "Go std.rnnn strength 100 vs Rust nnnoiseless-0.5.2"
        if args.rnnoise
        else "off",
    }
    try:
        with tempfile.TemporaryDirectory(dir=args.out) as tmp:
            scratch = Path(tmp)
            try:
                benchmark(args, scratch, report)
            except BaseException:
                # Keep inspection diagnostics but never copy raw images or media.
                for log in scratch.iterdir():
                    if log.suffix in (".json", ".stderr"):
                        log.rename(args.out / log.name)
                raise
        report["status"] = "measured, not qualified"
    except BaseException as exc:
        report["failure"] = repr(exc)
        raise
    finally:
        g.save(args.out / "report.json", report)


if __name__ == "__main__":
    main()
