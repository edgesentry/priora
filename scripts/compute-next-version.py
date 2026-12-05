#!/usr/bin/env python3
"""Compute the next priora release version from the last v* tag and commits.

With a previous tag, auto selects major from a subject type!: or a body/footer
BREAKING CHANGE: token, minor from a subject feat:, and patch otherwise. An
explicit bump of patch, minor, or major overrides that rule. With no previous
tag, the current Cargo.toml version is reused.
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
TYPE_RE = re.compile(r"^[a-zA-Z0-9_-]+(?:\(.+\))?!?:", re.IGNORECASE)
BANG_RE = re.compile(r"^[a-zA-Z0-9_-]+(?:\(.+\))?!:", re.IGNORECASE)
MINOR_RE = re.compile(r"^feat(?:\(.+\))?:", re.IGNORECASE)
BREAKING_RE = re.compile(r"^BREAKING[ -]CHANGE:", re.IGNORECASE | re.MULTILINE)
BUMP_CHOICES = ("auto", "patch", "minor", "major")

Commit = tuple[str, str]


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


def commits_since(tag: str) -> list[Commit]:
    if not tag:
        return []
    revisions = subprocess.run(
        ["git", "log", "--format=%H", f"{tag}..HEAD"],
        check=True,
        capture_output=True,
        text=True,
    )
    commits = []
    for revision in revisions.stdout.splitlines():
        details = subprocess.run(
            ["git", "show", "-s", "--format=%s%x00%b", revision],
            check=True,
            capture_output=True,
            text=True,
        )
        subject, separator, body = details.stdout.partition("\0")
        if not separator:
            raise SystemExit(f"error: could not read commit {revision}")
        commits.append((subject, body))
    return commits


def commits_from_text(text: str) -> list[Commit]:
    """Parse the legacy stdin format without matching types in body lines."""
    commits: list[Commit] = []
    for block in re.split(r"\n[\t ]*\n", text):
        if not block.strip():
            continue
        block = block.strip("\r\n")
        lines = block.splitlines()
        first_line = lines[0]
        if commits and (BREAKING_RE.match(first_line) or not TYPE_RE.match(first_line)):
            subject, body = commits[-1]
            commits[-1] = (subject, "\n\n".join(part for part in (body, block) if part))
        else:
            commits.append((first_line, "\n".join(lines[1:])))
    return commits


def bump_kind_from_commits(commits: list[Commit]) -> str:
    minor = False
    for subject, body in commits:
        if BANG_RE.match(subject) or BREAKING_RE.search(body):
            return "major"
        if MINOR_RE.match(subject):
            minor = True
    return "minor" if minor else "patch"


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
    commits: list[Commit],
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
            text = args.commits_file.read_text(encoding="utf-8")
        elif not sys.stdin.isatty():
            text = sys.stdin.read()
        else:
            text = ""
        commits = commits_from_text(text)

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
