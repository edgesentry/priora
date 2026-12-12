#!/usr/bin/env python3
"""Post-release offline smoke checks for priora release archives and tap builds."""

from __future__ import annotations

import argparse
import functools
import hashlib
import http.server
import json
import os
import re
import shutil
import socketserver
import subprocess
import sys
import tarfile
import tempfile
import threading
from pathlib import Path

SHA256_RE = re.compile(r"^[0-9a-fA-F]{64}$")
STRIPPED_ENV_VARS = (
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "PRIORA_SNAPSHOT_BASE_URL",
    "PRIORA_CACHE_DIR",
)


class SmokeError(RuntimeError):
    """Raised when a smoke check fails."""


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def parse_sha256_sidecar(sidecar_path: Path) -> str:
    text = sidecar_path.read_text(encoding="utf-8").strip()
    if not text:
        raise SmokeError(f"empty sha256 sidecar: {sidecar_path}")
    token = text.split()[0]
    if not SHA256_RE.fullmatch(token):
        raise SmokeError(f"invalid sha256 in {sidecar_path}: {token!r}")
    return token.lower()


def verify_archive_sha256(archive_path: Path, sidecar_path: Path) -> str:
    expected = parse_sha256_sidecar(sidecar_path)
    actual = sha256_file(archive_path).lower()
    if actual != expected:
        raise SmokeError(
            f"sha256 mismatch for {archive_path.name}: expected {expected}, got {actual}"
        )
    return actual


def extract_priora_from_archive(archive_path: Path, dest_dir: Path) -> Path:
    dest_dir.mkdir(parents=True, exist_ok=True)
    with tarfile.open(archive_path, "r:gz") as tar:
        candidates = []
        for member in tar.getmembers():
            if not member.isfile():
                continue
            member_path = Path(member.name)
            if member_path.is_absolute() or ".." in member_path.parts:
                raise SmokeError(f"unsafe archive member path: {member.name}")
            if member_path.name == "priora":
                candidates.append(member)
        if len(candidates) != 1:
            raise SmokeError(
                f"expected exactly one priora binary in {archive_path}, found {len(candidates)}"
            )
        target = dest_dir / "priora"
        extracted = tar.extractfile(candidates[0])
        if extracted is None:
            raise SmokeError(f"failed to extract priora from {archive_path}")
        with extracted, target.open("wb") as out:
            shutil.copyfileobj(extracted, out)
    target.chmod(0o755)
    return target


def clean_env(extra_env: dict[str, str] | None = None, unset: tuple[str, ...] = ()) -> dict[str, str]:
    env = os.environ.copy()
    for key in STRIPPED_ENV_VARS:
        env.pop(key, None)
    for key in unset:
        env.pop(key, None)
    if extra_env:
        env.update(extra_env)
    return env


def run_priora(
    bin_path: Path,
    args: list[str],
    *,
    cwd: Path | None = None,
    extra_env: dict[str, str] | None = None,
    unset: tuple[str, ...] = (),
    expect_code: int = 0,
) -> subprocess.CompletedProcess[bytes]:
    proc = subprocess.run(
        [str(bin_path), *args],
        cwd=str(cwd) if cwd is not None else None,
        env=clean_env(extra_env=extra_env, unset=unset),
        capture_output=True,
        check=False,
    )
    if proc.returncode != expect_code:
        stdout_text = proc.stdout.decode("utf-8", errors="replace")
        stderr_text = proc.stderr.decode("utf-8", errors="replace")
        raise SmokeError(
            f"priora {' '.join(args)} exited {proc.returncode} (expected {expect_code})\n"
            f"stdout:\n{stdout_text}\nstderr:\n{stderr_text}"
        )
    if expect_code == 0 and proc.stderr:
        stderr_text = proc.stderr.decode("utf-8", errors="replace")
        raise SmokeError(
            f"priora {' '.join(args)} wrote unexpected stderr:\n{stderr_text}"
        )
    return proc


def check_version(bin_path: Path, tag: str | None) -> None:
    proc = run_priora(bin_path, ["--version"])
    line = proc.stdout.decode("utf-8", errors="replace").strip()
    if tag is not None:
        expected_version = tag.removeprefix("v")
        expected = f"priora {expected_version}"
        if line != expected:
            raise SmokeError(f"version mismatch: expected {expected!r}, got {line!r}")
    elif not line.startswith("priora "):
        raise SmokeError(f"unexpected --version output: {line!r}")


def check_schema(bin_path: Path, fixtures_dir: Path, work_dir: Path) -> None:
    golden_path = fixtures_dir / "tests/golden/schema/committed.json"
    expected = golden_path.read_bytes()
    proc = run_priora(bin_path, ["schema"], cwd=work_dir)
    if proc.stdout != expected:
        raise SmokeError(
            f"priora schema output did not match {golden_path}"
        )


def golden_section(golden_path: Path, header: str) -> bytes:
    data = golden_path.read_bytes()
    marker = f"== {header}\n".encode("utf-8")
    start = data.find(marker)
    if start < 0:
        raise SmokeError(f"missing section {marker!r} in {golden_path}")
    body_start = start + len(marker)
    next_header = data.find(b"\n== ", body_start)
    if next_header < 0:
        return data[body_start:]
    return data[body_start : next_header + 1]


def check_v016_regressions(
    bin_path: Path, fixtures_dir: Path, work_dir: Path
) -> None:
    snappy_bundle = fixtures_dir / "fixtures/bundles/so101-search-snappy"
    snappy_golden = fixtures_dir / "tests/golden/local_answers/so101-search-snappy.txt"
    snappy_ask = run_priora(bin_path, ["ask-search", str(snappy_bundle)], cwd=work_dir)
    if snappy_ask.stdout != golden_section(snappy_golden, "ask-search"):
        raise SmokeError("snappy ask-search output did not match committed golden")

    intent_path = fixtures_dir / "intents/datasets_using_robot.json"
    snappy_query = run_priora(
        bin_path, ["query", str(snappy_bundle), str(intent_path)], cwd=work_dir
    )
    if snappy_query.stdout != golden_section(
        snappy_golden, "query datasets_using_robot.json exit 0"
    ):
        raise SmokeError("snappy query output did not match committed golden")

    so101_bundle = fixtures_dir / "fixtures/bundles/so101-search"
    rows_proc = run_priora(
        bin_path, ["query", str(so101_bundle), str(intent_path)], cwd=work_dir
    )
    try:
        rows = json.loads(rows_proc.stdout)
    except json.JSONDecodeError as exc:
        raise SmokeError(f"query output is not valid JSON: {exc}") from exc
    if not isinstance(rows, list) or not rows:
        raise SmokeError("query output must be a non-empty JSON array")
    for row in rows:
        if not isinstance(row, dict) or not isinstance(
            row.get("unresolved_conflict_ids"), list
        ):
            raise SmokeError(
                f"query row missing unresolved_conflict_ids list: {row!r}"
            )

    pinned_bundle = fixtures_dir / "fixtures/bundles/so101-pinned"
    compare_proc = run_priora(
        bin_path,
        ["compare", "--format", "json", str(pinned_bundle), str(so101_bundle)],
        cwd=work_dir,
    )
    try:
        diff_doc = json.loads(compare_proc.stdout)
    except json.JSONDecodeError as exc:
        raise SmokeError(f"compare --format json output is not valid JSON: {exc}") from exc
    for key in ("added_edges", "removed_edges", "new_or_changed_conflicts"):
        if key not in diff_doc or not isinstance(diff_doc[key], list):
            raise SmokeError(f"compare --format json missing list {key!r}")
    if not diff_doc["added_edges"]:
        raise SmokeError("compare --format json expected non-empty added_edges")

    so101_tree = work_dir / "tree-so101"
    run_priora(
        bin_path, ["publish-layout", str(so101_bundle), str(so101_tree)], cwd=work_dir
    )
    plan_proc = run_priora(
        bin_path, ["publish-upload-plan", str(so101_tree)], cwd=work_dir
    )
    try:
        plan_doc = json.loads(plan_proc.stdout)
    except json.JSONDecodeError as exc:
        raise SmokeError(f"publish-upload-plan output is not valid JSON: {exc}") from exc
    if plan_doc.get("format") != "priora-upload-plan":
        raise SmokeError(f"unexpected upload plan format: {plan_doc.get('format')!r}")
    keys = [obj.get("key") for obj in plan_doc.get("objects", [])]
    expected_index = "v1/snapshots/so101-search/search-index.parquet"
    if expected_index not in keys:
        raise SmokeError(f"publish-upload-plan missing {expected_index}: {keys}")
    if not keys or keys[-1] != "v1/latest/manifest.json":
        raise SmokeError(f"publish-upload-plan must end with v1/latest/manifest.json: {keys}")


def verify_published_manifest(tree_dir: Path, snapshot_id: str) -> None:
    snap_dir = tree_dir / "v1" / "snapshots" / snapshot_id
    snap_manifest_path = snap_dir / "manifest.json"
    latest_manifest_path = tree_dir / "v1" / "latest" / "manifest.json"
    if not snap_manifest_path.is_file() or not latest_manifest_path.is_file():
        raise SmokeError(f"missing published manifests under {tree_dir}")

    snap_manifest = json.loads(snap_manifest_path.read_text(encoding="utf-8"))
    latest_manifest = json.loads(latest_manifest_path.read_text(encoding="utf-8"))
    required_files = (
        "nodes.parquet",
        "edges.parquet",
        "conflicts.parquet",
        "skipped.parquet",
        "search-index.parquet",
    )
    snap_files = snap_manifest.get("files", {})
    latest_files = latest_manifest.get("files", {})
    for name in required_files:
        if name not in snap_files or name not in latest_files:
            raise SmokeError(f"manifest missing required file {name!r}")
        disk_file = snap_dir / name
        if not disk_file.is_file():
            raise SmokeError(f"missing published file {disk_file}")
        actual_sha = sha256_file(disk_file)
        if snap_files[name].get("sha256") != actual_sha:
            raise SmokeError(f"snapshot manifest sha256 mismatch for {name}")
        if latest_files[name].get("sha256") != actual_sha:
            raise SmokeError(f"latest manifest sha256 mismatch for {name}")

    if "manifest.json" not in latest_files:
        raise SmokeError("latest manifest missing manifest.json entry")
    if latest_files["manifest.json"].get("sha256") != sha256_file(snap_manifest_path):
        raise SmokeError("latest manifest sha256 mismatch for manifest.json")


class _RecordingHandler(http.server.SimpleHTTPRequestHandler):
    def __init__(self, *args, directory: str, request_log: list[str], lock: threading.Lock, **kwargs):
        self._request_log = request_log
        self._lock = lock
        super().__init__(*args, directory=directory, **kwargs)

    def parse_request(self) -> bool:
        ok = super().parse_request()
        if ok:
            with self._lock:
                self._request_log.append(f"{self.command} {self.path}")
        return ok

    def log_message(self, format: str, *args) -> None:  # noqa: A002
        return


class _LocalStaticServer:
    def __init__(self, root: Path) -> None:
        self.requests: list[str] = []
        self._lock = threading.Lock()
        handler = functools.partial(
            _RecordingHandler,
            directory=str(root),
            request_log=self.requests,
            lock=self._lock,
        )
        self._httpd = socketserver.ThreadingTCPServer(("127.0.0.1", 0), handler)
        self.url = f"http://127.0.0.1:{self._httpd.server_address[1]}"
        self._thread = threading.Thread(target=self._httpd.serve_forever, daemon=True)
        self._thread.start()

    def clear_requests(self) -> list[str]:
        with self._lock:
            previous = list(self.requests)
            self.requests.clear()
            return previous

    def close(self) -> None:
        self._httpd.shutdown()
        self._httpd.server_close()
        self._thread.join(timeout=5)


def check_publish_and_http_offline(
    bin_path: Path, fixtures_dir: Path, work_dir: Path
) -> None:
    scheduled_fixtures = fixtures_dir / "fixtures/scheduled-search"
    bundle_dir = work_dir / "scheduled-bundle"
    tree_dir = work_dir / "scheduled-tree"
    run_priora(
        bin_path,
        ["bundle", str(scheduled_fixtures), str(bundle_dir), "scheduled-smoke"],
        cwd=work_dir,
    )
    run_priora(
        bin_path, ["publish-layout", str(bundle_dir), str(tree_dir)], cwd=work_dir
    )
    verify_published_manifest(tree_dir, "scheduled-smoke")

    intent_path = fixtures_dir / "intents/datasets_using_robot.json"
    local_ask = run_priora(
        bin_path, ["ask-search", str(scheduled_fixtures)], cwd=work_dir
    ).stdout
    local_query = run_priora(
        bin_path, ["query", str(scheduled_fixtures), str(intent_path)], cwd=work_dir
    ).stdout

    cache_dir = work_dir / "cache"
    server = _LocalStaticServer(tree_dir)
    try:
        remote_ask = run_priora(
            bin_path,
            ["ask-search", "--base-url", server.url, "--cache-dir", str(cache_dir)],
            cwd=work_dir,
        ).stdout
        if remote_ask != local_ask:
            raise SmokeError("remote ask-search answer was not byte-identical to local fixture")

        remote_query = run_priora(
            bin_path,
            [
                "query",
                "--base-url",
                server.url,
                "--cache-dir",
                str(cache_dir),
                str(intent_path),
            ],
            cwd=work_dir,
        ).stdout
        if remote_query != local_query:
            raise SmokeError("remote query answer was not byte-identical to local fixture")

        online_requests = server.clear_requests()
        if not online_requests:
            raise SmokeError("expected online fetch to make requests to 127.0.0.1 server")

        offline_ask = run_priora(
            bin_path,
            [
                "ask-search",
                "--offline",
                "--base-url",
                server.url,
                "--cache-dir",
                str(cache_dir),
            ],
            cwd=work_dir,
        ).stdout
        if offline_ask != local_ask:
            raise SmokeError("offline ask-search answer was not byte-identical to local fixture")

        offline_query = run_priora(
            bin_path,
            [
                "query",
                "--offline",
                "--base-url",
                server.url,
                "--cache-dir",
                str(cache_dir),
                str(intent_path),
            ],
            cwd=work_dir,
        ).stdout
        if offline_query != local_query:
            raise SmokeError("offline query answer was not byte-identical to local fixture")

        offline_requests = server.clear_requests()
        if offline_requests:
            raise SmokeError(
                f"--offline made unexpected server requests: {offline_requests}"
            )
    finally:
        server.close()


def check_scheduled_requires_token(bin_path: Path, work_dir: Path) -> None:
    fake_bin = work_dir / "fake-bin"
    fake_bin.mkdir(parents=True, exist_ok=True)
    marker = work_dir / "curl-was-called"
    fake_curl = fake_bin / "curl"
    fake_curl.write_text(
        f"#!/bin/sh\nprintf called > '{marker}'\nexit 1\n", encoding="utf-8"
    )
    fake_curl.chmod(0o755)

    out_bundle = work_dir / "scheduled-no-token"
    proc = run_priora(
        bin_path,
        ["collect-search", "scheduled", str(out_bundle), "scheduled-smoke"],
        cwd=work_dir,
        extra_env={"PATH": f"{fake_bin}{os.pathsep}{os.environ.get('PATH', '')}"},
        unset=("PRIORA_GITHUB_TOKEN",),
        expect_code=2,
    )
    if proc.stdout:
        stdout_text = proc.stdout.decode("utf-8", errors="replace")
        raise SmokeError(f"failed collect-search scheduled wrote stdout:\n{stdout_text}")
    if b"PRIORA_GITHUB_TOKEN" not in proc.stderr:
        stderr_text = proc.stderr.decode("utf-8", errors="replace")
        raise SmokeError(
            f"collect-search scheduled missing PRIORA_GITHUB_TOKEN error:\n{stderr_text}"
        )
    if marker.exists():
        raise SmokeError("collect-search scheduled invoked curl before checking PRIORA_GITHUB_TOKEN")
    if out_bundle.exists():
        raise SmokeError("collect-search scheduled created output bundle without token")


def verify_tap_formula(
    formula_path: Path, tag: str, macos_sha256_path: Path, linux_sha256_path: Path
) -> None:
    text = formula_path.read_text(encoding="utf-8")
    version = tag.removeprefix("v")
    expected_macos_sha = parse_sha256_sidecar(macos_sha256_path)
    expected_linux_sha = parse_sha256_sidecar(linux_sha256_path)

    macos_match = re.search(
        r'on_macos\s+do.*?on_arm\s+do.*?url\s+"([^"]+)".*?sha256\s+"([0-9a-fA-F]{64})"',
        text,
        flags=re.DOTALL,
    )
    if not macos_match:
        raise SmokeError(f"missing on_macos/on_arm url+sha256 in {formula_path}")
    macos_url, macos_sha = macos_match.group(1), macos_match.group(2).lower()
    if f"/{tag}/priora-{version}-macos-arm64.tar.gz" not in macos_url:
        raise SmokeError(f"tap macOS URL does not match {tag}: {macos_url}")
    if macos_sha != expected_macos_sha:
        raise SmokeError(
            f"tap macOS sha256 mismatch: expected {expected_macos_sha}, got {macos_sha}"
        )

    linux_match = re.search(
        r'on_linux\s+do.*?on_intel\s+do.*?url\s+"([^"]+)".*?sha256\s+"([0-9a-fA-F]{64})"',
        text,
        flags=re.DOTALL,
    )
    if not linux_match:
        raise SmokeError(f"missing on_linux/on_intel url+sha256 in {formula_path}")
    linux_url, linux_sha = linux_match.group(1), linux_match.group(2).lower()
    if f"/{tag}/priora-{version}-linux-x86_64.tar.gz" not in linux_url:
        raise SmokeError(f"tap Linux URL does not match {tag}: {linux_url}")
    if linux_sha != expected_linux_sha:
        raise SmokeError(
            f"tap Linux sha256 mismatch: expected {expected_linux_sha}, got {linux_sha}"
        )


def resolve_bin_path(raw_bin: str | Path) -> Path:
    """Resolve --bin from cwd (when a path separator is present) or PATH."""
    if isinstance(raw_bin, Path):
        resolved = raw_bin.resolve()
    elif os.sep in raw_bin or (os.altsep and os.altsep in raw_bin):
        resolved = Path(raw_bin).resolve()
    else:
        found = shutil.which(raw_bin)
        if found is None:
            raise SmokeError(f"--bin command not found on PATH: {raw_bin!r}")
        resolved = Path(found).resolve()

    if not resolved.exists():
        raise SmokeError(f"--bin path does not exist: {resolved}")
    if not resolved.is_file():
        raise SmokeError(f"--bin path is not a file: {resolved}")
    if not os.access(resolved, os.X_OK):
        raise SmokeError(f"--bin path is not executable: {resolved}")
    return resolved


def run_smoke(args: argparse.Namespace) -> None:
    for attr in (
        "fixtures_dir",
        "archive",
        "sha256",
        "tap_formula",
        "macos_sha256",
        "linux_sha256",
    ):
        val = getattr(args, attr, None)
        if val is not None:
            setattr(args, attr, val.resolve())

    if args.tap_formula is not None:
        if not args.tag or args.macos_sha256 is None or args.linux_sha256 is None:
            raise SmokeError(
                "--tap-formula requires --tag, --macos-sha256, and --linux-sha256"
            )
        verify_tap_formula(
            args.tap_formula, args.tag, args.macos_sha256, args.linux_sha256
        )

    if args.bin is None and args.archive is None:
        if args.tap_formula is not None:
            return
        raise SmokeError("either --bin or --archive is required")
    if args.bin is not None and args.archive is not None:
        raise SmokeError("--bin and --archive are mutually exclusive")
    if args.bin is not None:
        args.bin = resolve_bin_path(args.bin)
    if args.archive is not None and args.sha256 is None:
        raise SmokeError("--archive requires --sha256")
    if args.fixtures_dir is None:
        raise SmokeError("--fixtures-dir is required")

    with tempfile.TemporaryDirectory(prefix="priora-smoke-") as tmp_str:
        work_dir = Path(tmp_str)
        if args.archive is not None:
            verify_archive_sha256(args.archive, args.sha256)
            bin_path = extract_priora_from_archive(args.archive, work_dir / "bin")
        else:
            bin_path = args.bin

        check_version(bin_path, args.tag)
        check_schema(bin_path, args.fixtures_dir, work_dir)
        check_v016_regressions(bin_path, args.fixtures_dir, work_dir)
        check_publish_and_http_offline(bin_path, args.fixtures_dir, work_dir)
        check_scheduled_requires_token(bin_path, work_dir)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Run post-release offline smoke checks for priora."
    )
    parser.add_argument("--tag", help="Release tag (for example v0.1.7)")
    parser.add_argument("--archive", type=Path, help="Release .tar.gz archive")
    parser.add_argument("--sha256", type=Path, help="Release .tar.gz.sha256 sidecar")
    parser.add_argument("--bin", help="Pre-installed priora binary path or command name")
    parser.add_argument(
        "--fixtures-dir",
        type=Path,
        help="Repository checkout at the release tag for fixtures and goldens",
    )
    parser.add_argument("--tap-formula", type=Path, help="Path to Formula/priora.rb")
    parser.add_argument(
        "--macos-sha256", type=Path, help="macOS .tar.gz.sha256 sidecar for tap check"
    )
    parser.add_argument(
        "--linux-sha256", type=Path, help="Linux .tar.gz.sha256 sidecar for tap check"
    )
    args = parser.parse_args(argv)
    try:
        run_smoke(args)
    except SmokeError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1
    print("post-release smoke checks passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
