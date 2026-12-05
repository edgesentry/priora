#!/usr/bin/env python3
"""Set [package].version in Cargo.toml and the root package row in Cargo.lock."""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

VERSION_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+(?:[.-][0-9A-Za-z.-]+)?$")
PACKAGE_VERSION_RE = re.compile(r'^version = "[0-9]+\.[0-9]+\.[0-9]+(?:[.-][0-9A-Za-z.-]+)?"\s*$')


def set_cargo_toml_version(path: Path, version: str) -> None:
    lines = path.read_text(encoding="utf-8").splitlines()
    section = None
    updated = []
    changed = False
    for line in lines:
        stripped = line.strip()
        if stripped.startswith("[") and stripped.endswith("]"):
            section = stripped
            updated.append(line)
            continue
        if section == "[package]" and stripped.startswith("version = "):
            if not PACKAGE_VERSION_RE.match(stripped):
                raise SystemExit(f"error: unexpected version line in {path}: {line}")
            line = re.sub(
                r'"[0-9]+\.[0-9]+\.[0-9]+(?:[.-][0-9A-Za-z.-]+)?"',
                f'"{version}"',
                line,
                count=1,
            )
            changed = True
        updated.append(line)
    if not changed:
        raise SystemExit(f"error: no [package] version found in {path}")
    path.write_text("\n".join(updated) + "\n", encoding="utf-8")


def set_lockfile_root_version(path: Path, package: str, version: str) -> None:
    text = path.read_text(encoding="utf-8")
    blocks = re.split(r"(?m)(?=^\[\[package\]\]\s*$)", text)
    prefix = blocks[0]
    replaced = False
    new_blocks = [prefix]
    for block in blocks[1:]:
        if (
            re.search(rf'(?m)^name = "{re.escape(package)}"\s*$', block)
            and not re.search(r'(?m)^source = ', block)
        ):
            new_block, count = re.subn(
                r'(?m)^version = "[^"]+"\s*$',
                f'version = "{version}"',
                block,
                count=1,
            )
            if count != 1:
                raise SystemExit(
                    f"error: could not update root package version in {path}"
                )
            block = new_block
            replaced = True
        new_blocks.append(block)
    if not replaced:
        raise SystemExit(f"error: root package {package} not found in {path}")
    path.write_text("".join(new_blocks), encoding="utf-8")


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        description="Set [package].version in Cargo.toml and Cargo.lock."
    )
    parser.add_argument("version", help="New package version without a v prefix")
    parser.add_argument("--cargo-toml", type=Path, default=Path("Cargo.toml"))
    parser.add_argument("--cargo-lock", type=Path, default=Path("Cargo.lock"))
    parser.add_argument("--package-name", default="priora")
    args = parser.parse_args(argv)
    if not VERSION_RE.fullmatch(args.version):
        raise SystemExit(f"error: invalid version: {args.version}")
    set_cargo_toml_version(args.cargo_toml, args.version)
    if args.cargo_lock.exists():
        set_lockfile_root_version(args.cargo_lock, args.package_name, args.version)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
