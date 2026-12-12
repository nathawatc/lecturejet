#!/usr/bin/env python3
"""Positive and negative checks for the locked workspace dependency contract."""

from __future__ import annotations

import json
import subprocess
import sys

EXPECTED = {
    "lecturejet-core": set(),
    "lecturejet-analysis": {"lecturejet-core"},
    "lecturejet-media": {
        "lecturejet-core",
        "gstreamer",
        "gstreamer-app",
        "gstreamer-audio",
        "gstreamer-video",
        "gstreamer-pbutils",
    },
    "lecturejet-publication": {"lecturejet-core", "rustix"},
    "lecturejet-app": {
        "lecturejet-core",
        "lecturejet-analysis",
        "lecturejet-media",
        "lecturejet-publication",
    },
    "lecturejet-cli": {
        "clap",
        "clap_complete",
        "serde",
        "serde_json",
        "toml",
    },
    "lecturejet-ui": {"lecturejet-core", "crossterm"},
    "lecturejet": {
        "lecturejet-core",
        "lecturejet-cli",
        "lecturejet-ui",
        "lecturejet-app",
        "signal-hook",
    },
}
FORBIDDEN = {
    "ffmpeg",
    "ffmpeg-sys-next",
    "gstreamer-editing-services",
    "gst-editing-services",
    "tokio",
    "async-std",
}


def validate(edges: dict[str, set[str]], closure: dict[str, set[str]]) -> list[str]:
    errors: list[str] = []
    for member, expected in EXPECTED.items():
        actual = edges.get(member, set())
        if actual != expected:
            errors.append(
                f"{member}: expected direct {sorted(expected)}, got {sorted(actual)}"
            )
    for member, packages in closure.items():
        if member != "lecturejet-media" and packages & FORBIDDEN:
            errors.append(
                f"{member}: forbidden transitive packages {sorted(packages & FORBIDDEN)}"
            )
    return errors


def metadata_graph() -> tuple[dict[str, set[str]], dict[str, set[str]]]:
    raw = subprocess.run(
        ["cargo", "metadata", "--locked", "--format-version", "1"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    metadata = json.loads(raw)
    packages = {package["id"]: package for package in metadata["packages"]}
    names = {package_id: package["name"] for package_id, package in packages.items()}
    workspace = {package_id for package_id in metadata["workspace_members"]}
    edges: dict[str, set[str]] = {}
    workspace_names = {packages[package_id]["name"] for package_id in workspace}
    expected_names = set(EXPECTED)
    if workspace_names != expected_names:
        missing = sorted(expected_names - workspace_names)
        extra = sorted(workspace_names - expected_names)
        raise AssertionError(
            f"workspace membership mismatch: missing={missing}, extra={extra}"
        )
    for package_id in workspace:
        package = packages[package_id]
        # Cargo metadata includes normal, dev, build, optional, and target-specific
        # declarations here; all direct edges are architectural edges.
        edges[package["name"]] = {
            dependency["name"] for dependency in package["dependencies"]
        }
    resolved = {node["id"]: node for node in metadata["resolve"]["nodes"]}

    def descendants(package_id: str, seen: set[str]) -> set[str]:
        if package_id in seen:
            return set()
        seen.add(package_id)
        result: set[str] = set()
        for dependency_id in resolved[package_id]["dependencies"]:
            result.add(names[dependency_id])
            result.update(descendants(dependency_id, seen))
        return result

    closure = {
        packages[package_id]["name"]: descendants(package_id, set())
        for package_id in workspace
    }
    return edges, closure


def main() -> int:
    edges, closure = metadata_graph()
    errors = validate(edges, closure)
    assert (
        validate(
            {name: set(value) for name, value in EXPECTED.items()},
            {name: set() for name in EXPECTED},
        )
        == []
    ), "positive fixture rejected"
    negative_edges = {name: set(value) for name, value in EXPECTED.items()}
    negative_edges["lecturejet-app"].add("lecturejet-cli")
    assert validate(negative_edges, {name: set() for name in EXPECTED}), (
        "negative direct-edge fixture accepted"
    )
    negative_closure = {name: set() for name in EXPECTED}
    negative_closure["lecturejet-core"].add("ffmpeg-sys-next")
    assert validate(
        {name: set(value) for name, value in EXPECTED.items()}, negative_closure
    ), "negative closure fixture accepted"
    if errors:
        print("architecture contract failed:", file=sys.stderr)
        print("\n".join(f"- {error}" for error in errors), file=sys.stderr)
        return 1
    print("architecture contract: positive graph and negative guards passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
