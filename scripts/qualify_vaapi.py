#!/usr/bin/env python3
"""Single-node correctness gate: python3 scripts/qualify_vaapi.py --run

Requires the release binary and system FFmpeg tools. Exit 77 means skipped,
not qualified. Resident means LectureJet's verified shared pool, not a claim
about physical driver copies. No unpinned discovery or other GPUs.
"""

import argparse
import hashlib
import json
import platform
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
BINARY = ROOT / "target/release/lecturejet"
DEVICE = Path("/dev/dri/renderD128")
COMMAND = "python3 scripts/qualify_vaapi.py --run"


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def run(args, status=0):
    result = subprocess.run(
        args,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )
    require(
        result.returncode == status,
        f"{args[0]} exited {result.returncode}, expected {status}: "
        f"{result.stdout[:1000]} {result.stderr[:1000]}",
    )
    if args[0] in ("ffmpeg", "ffprobe") and "-v" in args:
        require(not result.stderr, result.stderr[:1000])
    if status:
        require(not result.stdout, "unexpected stdout on failure")
        return result.stderr
    return result.stdout


def fixture(path, upload=False, long=False):
    size, seconds = ("1280x720", 20) if long else ("640x360", 4)
    video = ["-c:v", "ffv1"] if upload else ["-c:v", "libx264", "-preset", "veryfast"]
    # Exact 10 ms audio windows: silence [1.6, 2.4), leaving a 400 ms
    # interior cut with 200 ms margins, aligned to ten 25 fps frames.
    audio = (
        []
        if long
        else ["-af", "asetnsamples=n=480:p=0,volume=0:enable='between(n,160,239)'"]
    )
    run(
        [
            "ffmpeg",
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-f",
            "lavfi",
            "-i",
            f"testsrc2=s={size}:r=25:d={seconds}",
            "-f",
            "lavfi",
            "-i",
            f"sine=r=48000:d={seconds}",
            *audio,
            *video,
            "-threads",
            "2",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "pcm_s16le",
            path,
        ]
    )


def render(source, dest, codec, tag=None, device=DEVICE):
    args = [
        BINARY,
        "render",
        source,
        dest,
        "--json",
        "--non-interactive",
        "--progress",
        "off",
        "--hardware",
        "require",
        "--vaapi-device",
        device,
        "--video-codec",
        codec,
        "--container",
        dest.suffix[1:],
        "--margin",
        "200",
    ]
    if tag:
        args.extend(["--hevc-tag", tag])
    return args


def receipt(text, status, **expected):
    # Native diagnostics may precede the final CLI error on stderr.
    data = json.loads(text.strip().split("\n")[-1] if status else text)
    for key, value in dict(schema_version=1, exit_code=status, **expected).items():
        require(data[key] == value, f"expected {key}={value!r}, got {data}")
    return data


def clean(folder):
    stages = list(folder.glob(".lecturejet-stage-*"))
    require(not stages, f"leaked private stages: {stages}")


def inspect(path, codec, tag):
    # Decode both streams. MKV stream durations may be absent; use decoded
    # sample counts and frame PTS rather than trusting container duration.
    info = json.loads(
        run(
            [
                "ffprobe",
                "-v",
                "error",
                "-show_streams",
                "-show_format",
                "-show_frames",
                "-show_entries",
                "frame=media_type,pts_time,nb_samples,width,height,pix_fmt",
                "-of",
                "json",
                path,
            ]
        )
    )
    fmt = "mp4" if path.suffix == ".mp4" else "matroska"
    require(fmt in info["format"]["format_name"].split(","), "wrong container")
    streams = info["streams"]
    require(
        sorted(s["codec_type"] for s in streams) == ["audio", "video"], "wrong tracks"
    )
    audio, video = sorted(streams, key=lambda s: s["codec_type"])
    require(
        video["codec_name"] == codec and video["has_b_frames"] == 0,
        f"unexpected video: {video}",
    )
    if fmt == "mp4":
        require(video["codec_tag_string"] == (tag or "avc1"), "wrong MP4 video tag")
    require(
        (audio["codec_name"], audio["channels"], audio["sample_rate"])
        == ("aac", 1, "48000"),
        f"unexpected audio: {audio}",
    )
    frames = samples = 0
    for frame in info["frames"]:
        pts = float(frame["pts_time"])
        if frame["media_type"] == "video":
            require(
                (frame["width"], frame["height"], frame["pix_fmt"])
                == (640, 360, "yuv420p"),
                f"unexpected decoded picture: {frame}",
            )
            require(abs(pts - frames / 25) <= 0.001, f"video frame {frames}: PTS {pts}")
            frames += 1
        else:
            require(
                abs(pts - samples / 48000) <= 0.001,
                f"audio sample {samples}: PTS {pts}",
            )
            require(frame["nb_samples"] > 0, "empty audio frame")
            samples += frame["nb_samples"]
    # Allow one final partially padded AAC access unit, never missing PCM.
    require(
        frames == 90 and 172800 <= samples < 172800 + 1024,
        f"unexpected decoded extent: {frames} frames, {samples} samples",
    )


def rejection_cases(source):
    folder = source.parent
    missing = folder / "missing-device"
    for name, codec, tag, device, status in [
        ("invalid.mp4", "h264", None, missing, 1),
        ("bad-tag.mp4", "h264", "hvc1", DEVICE, 2),
        ("bad-tag.mkv", "hevc", "hev1", DEVICE, 2),
    ]:
        dest = folder / name
        text = run(render(source, dest, codec, tag, device), status)
        clean(folder)
        require(not dest.exists(), f"published {name} on failure")
        result = receipt(text, status, error="workflow" if status == 1 else "usage")
        reason = str(missing) if status == 1 else "hevc-tag"
        require(reason in result["message"], f"unrelated rejection: {result}")
        print("PASS rejection:", name, flush=True)


def cancel_active(folder):
    source, dest = folder / "long.mkv", folder / "cancel.mp4"
    fixture(source, long=True)
    sentinel = b"preserve existing destination"
    dest.write_bytes(sentinel)
    before = dest.stat().st_ino
    args = render(source, dest, "h264") + ["--force"]
    # Stage creation precedes analysis. Wait for muxed payload well beyond
    # the MP4 header, not a fixed sleep or a progress line from analysis.
    with (
        tempfile.TemporaryFile() as err,
        subprocess.Popen(
            args,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=err,
            text=True,
        ) as child,
    ):
        try:
            deadline = time.monotonic() + 30
            while child.poll() is None:
                if any(
                    p.stat().st_size >= 65536
                    for p in folder.glob(".lecturejet-stage-*/*")
                ):
                    child.send_signal(signal.SIGINT)
                    break
                require(
                    time.monotonic() < deadline, "no active staged render within 30s"
                )
                time.sleep(0.005)
            else:
                err.seek(0)
                raise RuntimeError(f"render exited before SIGINT: {err.read(1000)!r}")
            stdout, _ = child.communicate(timeout=10)
            require(not stdout, f"unexpected stdout after SIGINT: {stdout}")
            err.seek(0)
            text = err.read().decode()
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()
    clean(folder)
    require(
        dest.stat().st_ino == before and dest.read_bytes() == sentinel,
        "cancellation changed the destination",
    )
    require(child.returncode == 130, f"expected exit 130: {child.returncode} {text}")
    receipt(text, 130, error="cancelled")
    print("PASS active SIGINT, preserved destination and removed stage", flush=True)


def qualify(folder):
    resident = folder / "h264.mkv"
    fixture(resident)
    rejection_cases(resident)
    upload = folder / "ffv1.mkv"
    fixture(upload, upload=True)
    for source, lane in [(resident, "resident"), (upload, "upload")]:
        for codec, ext, tag in [
            ("h264", "mp4", None),
            ("h264", "mkv", None),
            ("hevc", "mp4", None),
            ("hevc", "mp4", "hev1"),
            ("hevc", "mp4", "hvc1"),
            ("hevc", "mkv", None),
        ]:
            dest = folder / f"{lane}-{codec}-{tag or 'default'}.{ext}"
            print("Checking", dest.name, flush=True)
            text = run(render(source, dest, codec, tag))
            clean(folder)
            expected_tag = (tag or "hev1") if codec == "hevc" and ext == "mp4" else None
            receipt(
                text,
                0,
                hardware=lane,
                device=str(DEVICE),
                video=codec + "_vaapi",
                audio="aac",
                container="mp4" if ext == "mp4" else "matroska",
                hevc_tag=expected_tag,
                warning=None,
                output=str(dest),
                bytes=dest.stat().st_size,
                cuts=1,
                frames=90,
                samples=172800,
            )
            inspect(dest, codec, expected_tag)
            print("PASS", dest.name, flush=True)
            dest.unlink()
    cancel_active(folder)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", action="store_true", help=f"qualify only {DEVICE}")
    if not parser.parse_args().run:
        print(f"SKIP: opt in with {COMMAND}", file=sys.stderr)
        return 77
    if not DEVICE.exists():
        print(
            f"SKIP: {DEVICE} not visible. Run on the host: {COMMAND}", file=sys.stderr
        )
        return 77
    require(
        DEVICE.is_char_device() and not DEVICE.is_symlink(), f"invalid node: {DEVICE}"
    )
    print(platform.platform(), DEVICE, run([BINARY, "--version"]).strip())
    print("Release SHA256:", hashlib.sha256(BINARY.read_bytes()).hexdigest())
    for tool in ("ffmpeg", "ffprobe"):
        print(run([tool, "-version"]).splitlines()[0])
    with tempfile.TemporaryDirectory(prefix="lecturejet-qualify-") as scratch:
        qualify(Path(scratch))
    print(f"PASS single-device VAAPI qualification: {DEVICE}")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (
        OSError,
        RuntimeError,
        ValueError,
        KeyError,
        TypeError,
        subprocess.TimeoutExpired,
    ) as error:
        sys.exit(f"FAIL: {error}")
