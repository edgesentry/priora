#!/usr/bin/env python3
"""Compute the next priora release version from the last v* tag and commits.

The bump rule matches edgesentry/edgesentry-rs: with a previous tag, auto
selects major on BREAKING CHANGE or a Conventional Commits '!' type, minor on
feat, and patch otherwise. An explicit bump of patch, minor, or major overrides
that rule. With no previous tag, the current Cargo.toml version is reused.
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
import tomllib
from pathlib import Path

VERSION_RE = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+(?:[.-][0-9A-Za-z.-]+)?")
CORE_VERSION_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+$")
MAJOR_RE = re.compile(
    r"BREAKING CHANGE|^[a-zA-Z0-9_-]+(\(.+\))?!:",
    re.IGNORECASE | re.MULTILINE,
)
MINOR_RE = re.compile(r"^feat(\(.+\))?:", re.IGNORECASE | re.MULTILINE)
BUMP_CHOICES = ("auto", "patch", "minor", "major")


def read_package_version(cargo_toml: Path) -> str:
    data = tomllib.loads(cargo_toml.read_text(encoding="utf-8"))
    try:
        version = data["package"]["version"]
    except KeyError as exc:
        raise SystemExit(f"error: {cargo_toml} has no [package].version") from exc
    if not isinstance(version, str) or version.startswith("v"):
        raise SystemExit(
            f"error: Cargo.toml version must not start with v (got {version})"
        )
    if not VERSION_RE.fullmatch(version):
        raise SystemExit(f"error: invalid version: {version}")
    return version


def last_v_tag() -> str:
    listed = subprocess.run(
        ["git", "tag", "--list", "v*", "--sort=-v:refname"],
        check=True,
        capture_output=True,
        text=True,
    )
    for line in listed.stdout.splitlines():
        tag = line.strip()
        if tag:
            return tag
    return ""


def commits_since(tag: str) -> str:
    if not tag:
        return ""
    log = subprocess.run(
        ["git", "log", "--format=%s%n%b", f"{tag}..HEAD"],
        check=True,
        capture_output=True,
        text=True,
    )
    return log.stdout


def bump_kind_from_commits(commits: str) -> str:
    if MAJOR_RE.search(commits):
        return "major"
    if MINOR_RE.search(commits):
        return "minor"
    return "patch"


def apply_bump(current: str, kind: str) -> str:
    if not CORE_VERSION_RE.fullmatch(current):
        raise SystemExit(
            f"error: cannot bump pre-release version {current}; use x.y.z"
        )
    major, minor, patch = (int(part) for part in current.split("."))
    if kind == "major":
        major += 1
        minor = 0
        patch = 0
    elif kind == "minor":
        minor += 1
        patch = 0
    elif kind == "patch":
        patch += 1
    else:
        raise SystemExit(f"error: invalid bump kind: {kind}")
    return f"{major}.{minor}.{patch}"


def compute(
    current_version: str,
    last_tag: str,
    commits: str,
    bump: str,
) -> dict[str, str]:
    if bump not in BUMP_CHOICES:
        raise SystemExit(
            f"error: bump must be one of {', '.join(BUMP_CHOICES)} (got {bump})"
        )
    if not last_tag:
        return {
            "current_version": current_version,
            "last_tag": "",
            "bump_kind": "initial",
            "next_version": current_version,
        }
    kind = bump if bump != "auto" else bump_kind_from_commits(commits)
    return {
        "current_version": current_version,
        "last_tag": last_tag,
        "bump_kind": kind,
        "next_version": apply_bump(current_version, kind),
    }


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        description="Compute the next priora release version."
    )
    parser.add_argument(
        "--current-version",
        help="Current x.y.z version; default: [package].version in Cargo.toml",
    )
    parser.add_argument(
        "--cargo-toml",
        type=Path,
        default=Path("Cargo.toml"),
        help="Cargo.toml to read when --current-version is omitted",
    )
    parser.add_argument(
        "--last-tag",
        default=None,
        help="Previous v* tag; empty string means none. Default with --from-git: highest v* tag",
    )
    parser.add_argument(
        "--commits-file",
        type=Path,
        help="Commit subjects and bodies; default: stdin when not using --from-git",
    )
    parser.add_argument(
        "--bump",
        default="auto",
        choices=BUMP_CHOICES,
        help="auto uses the commit rule; patch, minor, or major override it",
    )
    parser.add_argument(
        "--from-git",
        action="store_true",
        help="Read the last v* tag and commits since that tag from git",
    )
    args = parser.parse_args(argv)

    current = args.current_version or read_package_version(args.cargo_toml)
    if args.from_git:
        last_tag = last_v_tag() if args.last_tag is None else args.last_tag
        commits = commits_since(last_tag)
    else:
        last_tag = "" if args.last_tag is None else args.last_tag
        if args.commits_file is not None:
            commits = args.commits_file.read_text(encoding="utf-8")
        elif not sys.stdin.isatty():
            commits = sys.stdin.read()
        else:
            commits = ""

    result = compute(current, last_tag, commits, args.bump)
    for key in ("current_version", "last_tag", "bump_kind", "next_version"):
        sys.stdout.write(f"{key}={result[key]}\n")
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main(sys.argv[1:]))
    except subprocess.CalledProcessError as exc:
        sys.stderr.write(exc.stderr or str(exc))
        raise SystemExit(exc.returncode) from exc
