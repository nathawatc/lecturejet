"""Build private RNNoise review clips from a contiguous single-track Gate 0 input.

Run from the repository root after building the release CLI and `listen` example.
The decoder and model run from the beginning, not from the requested clip offsets.
"""

import argparse
import json
import subprocess
from pathlib import Path

import gate0
from gate0 import RATE


def clips(command, log, starts, length):
    # Capture only the requested excerpts, never the whole lecture.
    with (
        log.open("wb") as err,
        subprocess.Popen(command, stdout=subprocess.PIPE, stderr=err) as child,
    ):
        pos = 0
        parts = [bytearray() for _ in starts]
        while chunk := child.stdout.read(65536):
            end = pos + len(chunk)
            for start, part in zip(starts, parts):
                left, right = max(pos, start * 4), min(end, (start + length) * 4)
                if right > left:
                    part.extend(chunk[left - pos : right - pos])
            pos = end
        if child.wait() or pos % 4:
            raise RuntimeError(f"decoder failed; see {log}")
    return pos // 4, parts


def write_clip(path, pcm, start, cuts):
    end = start + len(pcm) // 4
    with subprocess.Popen(
        [
            "ffmpeg",
            "-nostdin",
            "-v",
            "error",
            "-n",
            "-f",
            "f32le",
            "-ar",
            str(RATE),
            "-ac",
            "1",
            "-i",
            "pipe:0",
            "-c:a",
            "pcm_f32le",
            path,
        ],
        stdin=subprocess.PIPE,
    ) as encoder:
        cursor = start
        for a, b in cuts:
            if b <= start or a >= end:
                continue
            encoder.stdin.write(pcm[(cursor - start) * 4 : (max(start, a) - start) * 4])
            cursor = min(end, b)
        encoder.stdin.write(pcm[(cursor - start) * 4 :])
        encoder.stdin.close()
        if encoder.wait():
            raise RuntimeError(f"encoding {path} failed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--benchmark",
        action="store_true",
        help="time both release CLIs with RNNoise on",
    )
    parser.add_argument("source", type=Path)
    parser.add_argument("out", type=Path)
    parser.add_argument(
        "starts",
        type=int,
        nargs="+",
        help="up to 12 eight-second excerpts, offsets in seconds",
    )
    args = parser.parse_args()
    if (
        min(args.starts) < 0
        or len(args.starts) > 12
        or len(set(args.starts)) != len(args.starts)
    ):
        parser.error("choose up to 12 distinct nonnegative offsets")
    starts = [s * RATE for s in args.starts]
    source = args.source.resolve(strict=True)
    out = args.out.resolve()
    out.mkdir(mode=0o700)
    oracle = out / "oracle"
    subprocess.run(["go", "build", "-o", oracle, "scripts/gate0_oracle.go"], check=True)
    commands = {
        "control": [
            "ffmpeg",
            "-nostdin",
            "-v",
            "error",
            "-i",
            source,
            "-map",
            "0:a:0",
            "-ac",
            "1",
            "-ar",
            str(RATE),
            "-f",
            "f32le",
            "pipe:1",
        ],
        "go": [oracle, source, "--listen"],
        "rust": ["target/release/examples/listen", source],
    }
    total = None
    for mode, cmd in commands.items():
        log = out / f"{mode}.log"
        n, parts = clips(cmd, log, starts, 8 * RATE)
        if total is not None and n != total:
            raise ValueError("decoded extents differ")
        total = n
        if mode == "go":
            cuts = json.loads(log.read_text())["original"]["cuts"]
        else:
            result = subprocess.check_output(
                [
                    "target/release/lecturejet",
                    "analyze",
                    source,
                    "--dump-cuts",
                    *(["--rnnoise"] if mode == "rust" else []),
                ],
                text=True,
            )
            cuts = [
                list(map(int, line.split()[1:]))
                for line in result.splitlines()
                if line.startswith("cut ")
            ]
        (out / f"{mode}.json").write_text(json.dumps(cuts))
        for start, part in zip(starts, parts):
            if not part:
                raise ValueError("excerpt starts beyond EOF")
            prefix = f"{start // RATE:04}-{mode}"
            write_clip(out / f"{prefix}.wav", part, start, [])
            write_clip(out / f"{prefix}-cut.wav", part, start, cuts)

    if args.benchmark:
        paths = [source, gate0.GO, gate0.RUST, gate0.ROOT / "Cargo.lock"]
        hashes = {str(p): gate0.sha256(p) for p in paths}
        report = {
            "observed_s": total / RATE,
            "runs": [],
            "host": gate0.host(),
            "before": gate0.snapshot(),
            "sha256": hashes,
        }
        gate0.measure(report, out, source, 7, "--rnnoise")
        gate0.save(out / "benchmark.json", report)
        if any(gate0.sha256(p) != hashes[str(p)] for p in paths):
            raise ValueError("input or build changed during benchmark")
        for row in report["runs"]:
            if row["engine"] == "rust" and (
                row["rust"]["samples"] != total
                or row["rust"]["rnnoise"] != "nnnoiseless-0.5.2"
            ):
                raise ValueError("unexpected Rust extent or model")
        print(report["median"])


if __name__ == "__main__":
    main()
