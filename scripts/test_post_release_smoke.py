#!/usr/bin/env python3
"""Deterministic offline tests for scripts/post-release-smoke.py and its workflow."""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import io
import json
import os
import re
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
SCRIPT_PATH = REPO_ROOT / "scripts" / "post-release-smoke.py"
WORKFLOW_PATH = REPO_ROOT / ".github" / "workflows" / "post-release-smoke.yml"

SPEC = importlib.util.spec_from_file_location("post_release_smoke", SCRIPT_PATH)
assert SPEC is not None and SPEC.loader is not None
SMOKE = importlib.util.module_from_spec(SPEC)
sys.modules["post_release_smoke"] = SMOKE
SPEC.loader.exec_module(SMOKE)


FAKE_PRIORA_TEMPLATE = """#!/usr/bin/env python3
import hashlib
import json
import os
import shutil
import subprocess
import sys
import urllib.request
from pathlib import Path

MODE = os.environ.get("FAKE_PRIORA_MODE", "ok")
FIXTURES = Path(os.environ["FAKE_PRIORA_FIXTURES"])
STATE_DIR = Path(os.environ["FAKE_PRIORA_STATE"])
REQUIRE_ABS_EXISTS = os.environ.get("FAKE_PRIORA_REQUIRE_ABS_EXISTS") == "1"

def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()

def require_abs_exists(raw_path: str) -> None:
    if not REQUIRE_ABS_EXISTS:
        return
    p = Path(raw_path)
    if not p.is_absolute() or not p.exists():
        sys.stderr.write(f"error: expected resolved existing path, got {raw_path!r} in cwd={os.getcwd()}\\n")
        sys.exit(2)

args = sys.argv[1:]
if args == ["--version"]:
    if MODE == "wrong_version":
        print("priora 0.1.6")
    else:
        print("priora 0.1.7")
    sys.exit(0)

if args == ["schema"]:
    text = (FIXTURES / "tests/golden/schema/committed.json").read_text(encoding="utf-8")
    if MODE == "stale_schema":
        text = text.replace("Robot", "StaleRobot", 1)
    sys.stdout.write(text)
    sys.exit(0)

if args[0] == "ask-search":
    if "--offline" in args:
        if MODE == "offline_fetches":
            base_url = args[args.index("--base-url") + 1]
            urllib.request.urlopen(f"{base_url}/v1/latest/manifest.json").read()
        elif MODE == "offline_head_fetches":
            base_url = args[args.index("--base-url") + 1]
            req = urllib.request.Request(f"{base_url}/v1/latest/manifest.json", method="HEAD")
            urllib.request.urlopen(req).read()
        sys.stdout.buffer.write((STATE_DIR / "cached_ask.txt").read_bytes())
        sys.exit(0)
    if "--base-url" in args:
        base_url = args[args.index("--base-url") + 1]
        urllib.request.urlopen(f"{base_url}/v1/latest/manifest.json").read()
        answer = (STATE_DIR / "local_ask.txt").read_text(encoding="utf-8")
        if MODE == "remote_differs":
            answer = answer + "\\nMUTATED\\n"
        elif MODE == "remote_crlf_differs":
            answer = answer.replace("\\n", "\\r\\n")
        answer_bytes = answer.encode("utf-8")
        (STATE_DIR / "cached_ask.txt").write_bytes(answer_bytes)
        sys.stdout.buffer.write(answer_bytes)
        sys.exit(0)
    target = Path(args[1])
    require_abs_exists(args[1])
    if target.name == "so101-search-snappy":
        if MODE == "broken_snappy":
            sys.stderr.write("Parquet error: Disabled feature at compile time: snap\\n")
            sys.exit(2)
        text = (FIXTURES / "tests/golden/local_answers/so101-search-snappy.txt").read_text(encoding="utf-8")
        start = text.index("== ask-search\\n") + len("== ask-search\\n")
        end = text.index("\\n== ", start)
        sys.stdout.write(text[start:end + 1])
        sys.exit(0)
    text = (FIXTURES / "tests/golden/local_answers/scheduled-search.txt").read_text(encoding="utf-8")
    start = text.index("== ask-search\\n") + len("== ask-search\\n")
    end = text.index("\\n== ", start)
    out = text[start:end + 1]
    (STATE_DIR / "local_ask.txt").write_text(out, encoding="utf-8")
    sys.stdout.write(out)
    sys.exit(0)

if args[0] == "query":
    if "--offline" in args:
        if MODE == "offline_fetches":
            base_url = args[args.index("--base-url") + 1]
            urllib.request.urlopen(f"{base_url}/v1/latest/manifest.json").read()
        sys.stdout.write((STATE_DIR / "cached_query.json").read_text(encoding="utf-8"))
        sys.exit(0)
    if "--base-url" in args:
        base_url = args[args.index("--base-url") + 1]
        urllib.request.urlopen(f"{base_url}/v1/latest/manifest.json").read()
        answer = (STATE_DIR / "local_query.json").read_text(encoding="utf-8")
        (STATE_DIR / "cached_query.json").write_text(answer, encoding="utf-8")
        sys.stdout.write(answer)
        sys.exit(0)
    target = Path(args[1])
    require_abs_exists(args[1])
    require_abs_exists(args[2])
    if target.name == "so101-search-snappy":
        text = (FIXTURES / "tests/golden/local_answers/so101-search-snappy.txt").read_text(encoding="utf-8")
        marker = "== query datasets_using_robot.json exit 0\\n"
        start = text.index(marker) + len(marker)
        end = text.index("\\n== ", start)
        sys.stdout.write(text[start:end + 1])
        sys.exit(0)
    if target.name == "so101-search":
        if MODE == "missing_conflict_key":
            sys.stdout.write('[{"id":"x","label":"x"}]\\n')
        else:
            sys.stdout.write('[{"id":"x","label":"x","unresolved_conflict_ids":[]}]\\n')
        sys.exit(0)
    out = '[{"id":"arash2060/so101-generalist-pretrain-v1","unresolved_conflict_ids":[]}]\\n'
    (STATE_DIR / "local_query.json").write_text(out, encoding="utf-8")
    sys.stdout.write(out)
    sys.exit(0)

if args[0] == "compare":
    if MODE == "empty_compare":
        print(json.dumps({"added_edges": [], "removed_edges": [], "new_or_changed_conflicts": []}))
    else:
        print(json.dumps({"added_edges": [{"from": "a", "to": "b"}], "removed_edges": [], "new_or_changed_conflicts": []}))
    sys.exit(0)

if args[0] == "bundle":
    src, dst, _snap_id = Path(args[1]), Path(args[2]), args[3]
    dst.mkdir(parents=True, exist_ok=True)
    for f in src.iterdir():
        if f.is_file():
            shutil.copy2(f, dst / f.name)
    (dst / "manifest.json").write_text('{"snapshot_id":"scheduled-smoke"}\\n', encoding="utf-8")
    sys.exit(0)

if args[0] == "publish-layout":
    require_abs_exists(args[1])
    src, out = Path(args[1]), Path(args[2])
    snap_id = "so101-search" if src.name == "so101-search" else "scheduled-smoke"
    snap_dir = out / "v1" / "snapshots" / snap_id
    latest_dir = out / "v1" / "latest"
    snap_dir.mkdir(parents=True, exist_ok=True)
    latest_dir.mkdir(parents=True, exist_ok=True)
    files_meta = {}
    for name in ("nodes.parquet", "edges.parquet", "conflicts.parquet", "skipped.parquet"):
        p = src / name
        if p.is_file():
            if MODE == "omit_skipped" and name == "skipped.parquet":
                continue
            data = p.read_bytes()
            (snap_dir / name).write_bytes(data)
            files_meta[name] = {"sha256": sha256_bytes(data)}
    idx_bytes = b"PAR1fake-search-index"
    (snap_dir / "search-index.parquet").write_bytes(idx_bytes)
    files_meta["search-index.parquet"] = {"sha256": sha256_bytes(idx_bytes)}
    if MODE == "corrupt_manifest_sha":
        files_meta["search-index.parquet"]["sha256"] = "0" * 64
    snap_manifest_bytes = (json.dumps({"format": "priora-snapshot", "files": files_meta}) + "\\n").encode("utf-8")
    (snap_dir / "manifest.json").write_bytes(snap_manifest_bytes)
    latest_files = dict(files_meta)
    latest_files["manifest.json"] = {"sha256": sha256_bytes(snap_manifest_bytes)}
    latest_bytes = (json.dumps({"format": "priora-snapshot-pointer", "files": latest_files}) + "\\n").encode("utf-8")
    (latest_dir / "manifest.json").write_bytes(latest_bytes)
    sys.exit(0)

if args[0] == "publish-upload-plan":
    if MODE == "bad_upload_plan":
        print(json.dumps({"format": "priora-upload-plan", "objects": [{"key": "v1/snapshots/so101-search/nodes.parquet"}]}))
    else:
        print(json.dumps({
            "format": "priora-upload-plan",
            "objects": [
                {"key": "v1/snapshots/so101-search/search-index.parquet"},
                {"key": "v1/latest/manifest.json"},
            ],
        }))
    sys.exit(0)

if args[0] == "collect-search" and args[1] == "scheduled":
    if MODE == "allow_unauth_scheduled":
        subprocess.run(["curl", "https://example.invalid"], check=False)
        Path(args[2]).mkdir(parents=True, exist_ok=True)
        sys.exit(0)
    if not os.environ.get("PRIORA_GITHUB_TOKEN"):
        sys.stderr.write("error: collect-search scheduled requires PRIORA_GITHUB_TOKEN\\n")
        sys.exit(2)
    sys.exit(0)

sys.stderr.write(f"unexpected args: {args}\\n")
sys.exit(2)
"""


def build_archive(tmp_dir: Path, bin_content: str, member_name: str = "priora-0.1.7-linux-x86_64/priora") -> tuple[Path, Path]:
    tmp_dir.mkdir(parents=True, exist_ok=True)
    archive = tmp_dir / "priora-0.1.7-linux-x86_64.tar.gz"
    data = bin_content.encode("utf-8")
    with tarfile.open(archive, "w:gz") as tar:
        info = tarfile.TarInfo(name=member_name)
        info.size = len(data)
        info.mode = 0o755
        tar.addfile(info, io.BytesIO(data))
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    sidecar = tmp_dir / "priora-0.1.7-linux-x86_64.tar.gz.sha256"
    sidecar.write_text(f"{digest}  {archive.name}\n", encoding="utf-8")
    return archive, sidecar


class PostReleaseSmokeTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory(prefix="priora-smoke-unit-")
        self.tmp = Path(self._tmp.name)
        self.state_dir = self.tmp / "state"
        self.state_dir.mkdir()
        self.old_env = {
            "FAKE_PRIORA_MODE": os.environ.get("FAKE_PRIORA_MODE"),
            "FAKE_PRIORA_FIXTURES": os.environ.get("FAKE_PRIORA_FIXTURES"),
            "FAKE_PRIORA_STATE": os.environ.get("FAKE_PRIORA_STATE"),
        }
        os.environ["FAKE_PRIORA_MODE"] = "ok"
        os.environ["FAKE_PRIORA_FIXTURES"] = str(REPO_ROOT)
        os.environ["FAKE_PRIORA_STATE"] = str(self.state_dir)
        self.archive, self.sidecar = build_archive(self.tmp, FAKE_PRIORA_TEMPLATE)

    def tearDown(self) -> None:
        for key, value in self.old_env.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value
        self._tmp.cleanup()

    def run_cli(self, *extra_args: str) -> int:
        return SMOKE.main(
            [
                "--tag",
                "v0.1.7",
                "--archive",
                str(self.archive),
                "--sha256",
                str(self.sidecar),
                "--fixtures-dir",
                str(REPO_ROOT),
                *extra_args,
            ]
        )

    def test_happy_path_passes(self) -> None:
        self.assertEqual(self.run_cli(), 0)

    def test_wrong_sha256_fails(self) -> None:
        self.sidecar.write_text(f"{'0' * 64}  {self.archive.name}\n", encoding="utf-8")
        self.assertNotEqual(self.run_cli(), 0)

    def test_unsafe_archive_member_fails(self) -> None:
        bad_archive, bad_sidecar = build_archive(
            self.tmp / "bad", FAKE_PRIORA_TEMPLATE, member_name="../priora"
        )
        rc = SMOKE.main(
            [
                "--tag",
                "v0.1.7",
                "--archive",
                str(bad_archive),
                "--sha256",
                str(bad_sidecar),
                "--fixtures-dir",
                str(REPO_ROOT),
            ]
        )
        self.assertNotEqual(rc, 0)

    def test_broken_inputs_fail_every_check(self) -> None:
        modes = [
            "wrong_version",
            "stale_schema",
            "broken_snappy",
            "missing_conflict_key",
            "empty_compare",
            "bad_upload_plan",
            "omit_skipped",
            "corrupt_manifest_sha",
            "remote_differs",
            "offline_fetches",
            "allow_unauth_scheduled",
        ]
        for mode in modes:
            with self.subTest(mode=mode):
                os.environ["FAKE_PRIORA_MODE"] = mode
                self.assertNotEqual(
                    self.run_cli(), 0, f"expected smoke script to fail for mode={mode}"
                )

    def test_offline_head_request_fails(self) -> None:
        os.environ["FAKE_PRIORA_MODE"] = "offline_head_fetches"
        self.assertNotEqual(
            self.run_cli(), 0, "expected smoke script to fail on offline HEAD request"
        )

    def test_remote_crlf_difference_fails(self) -> None:
        os.environ["FAKE_PRIORA_MODE"] = "remote_crlf_differs"
        self.assertNotEqual(
            self.run_cli(), 0, "expected smoke script to fail on CRLF vs LF difference"
        )

    def test_tap_formula_verification_passes_and_fails_on_bad_sha(self) -> None:
        macos_sha = "a" * 64
        linux_sha = "b" * 64
        macos_sidecar = self.tmp / "macos.sha256"
        linux_sidecar = self.tmp / "linux.sha256"
        macos_sidecar.write_text(f"{macos_sha}  priora-0.1.7-macos-arm64.tar.gz\n", encoding="utf-8")
        linux_sidecar.write_text(f"{linux_sha}  priora-0.1.7-linux-x86_64.tar.gz\n", encoding="utf-8")

        formula = self.tmp / "priora.rb"
        formula.write_text(
            f'''class Priora < Formula
  on_macos do
    on_arm do
      url "https://github.com/edgesentry/priora/releases/download/v0.1.7/priora-0.1.7-macos-arm64.tar.gz"
      sha256 "{macos_sha}"
    end
  end
  on_linux do
    on_intel do
      url "https://github.com/edgesentry/priora/releases/download/v0.1.7/priora-0.1.7-linux-x86_64.tar.gz"
      sha256 "{linux_sha}"
    end
  end
end
''',
            encoding="utf-8",
        )
        self.assertEqual(
            SMOKE.main(
                [
                    "--tag",
                    "v0.1.7",
                    "--tap-formula",
                    str(formula),
                    "--macos-sha256",
                    str(macos_sidecar),
                    "--linux-sha256",
                    str(linux_sidecar),
                ]
            ),
            0,
        )

        # Corrupt macOS sha256 in formula -> must fail
        formula.write_text(formula.read_text(encoding="utf-8").replace(macos_sha, "c" * 64), encoding="utf-8")
        self.assertNotEqual(
            SMOKE.main(
                [
                    "--tag",
                    "v0.1.7",
                    "--tap-formula",
                    str(formula),
                    "--macos-sha256",
                    str(macos_sidecar),
                    "--linux-sha256",
                    str(linux_sidecar),
                ]
            ),
            0,
        )

    def test_relative_paths_are_resolved_before_subprocess(self) -> None:
        old_cwd = Path.cwd()
        old_req = os.environ.get("FAKE_PRIORA_REQUIRE_ABS_EXISTS")
        self.addCleanup(os.chdir, old_cwd)
        if old_req is None:
            self.addCleanup(os.environ.pop, "FAKE_PRIORA_REQUIRE_ABS_EXISTS", None)
        else:
            self.addCleanup(os.environ.__setitem__, "FAKE_PRIORA_REQUIRE_ABS_EXISTS", old_req)

        os.environ["FAKE_PRIORA_REQUIRE_ABS_EXISTS"] = "1"
        resolved_tmp = self.tmp.resolve()
        os.chdir(resolved_tmp)

        rel_fixtures = os.path.relpath(REPO_ROOT, resolved_tmp)
        self.assertFalse(Path(rel_fixtures).is_absolute())

        rc_archive = SMOKE.main(
            [
                "--tag",
                "v0.1.7",
                "--archive",
                self.archive.name,
                "--sha256",
                self.sidecar.name,
                "--fixtures-dir",
                rel_fixtures,
            ]
        )
        self.assertEqual(rc_archive, 0)

        rel_bin = Path("fake-priora")
        rel_bin.write_text(FAKE_PRIORA_TEMPLATE, encoding="utf-8")
        rel_bin.chmod(0o755)
        rc_bin = SMOKE.main(
            [
                "--tag",
                "v0.1.7",
                "--bin",
                "./fake-priora",
                "--fixtures-dir",
                rel_fixtures,
            ]
        )
        self.assertEqual(rc_bin, 0)

    def test_bare_bin_name_uses_path_lookup(self) -> None:
        old_cwd = Path.cwd()
        old_path = os.environ.get("PATH", "")
        self.addCleanup(os.chdir, old_cwd)
        self.addCleanup(os.environ.__setitem__, "PATH", old_path)

        path_dir = self.tmp / "path-bin"
        path_dir.mkdir()
        path_bin = path_dir / "fake-priora"
        path_bin.write_text(FAKE_PRIORA_TEMPLATE, encoding="utf-8")
        path_bin.chmod(0o755)

        empty_cwd = self.tmp / "empty-cwd"
        empty_cwd.mkdir()
        os.chdir(empty_cwd)
        os.environ["PATH"] = f"{path_dir}{os.pathsep}{old_path}"

        rc = SMOKE.main(
            [
                "--tag",
                "v0.1.7",
                "--bin",
                "fake-priora",
                "--fixtures-dir",
                str(REPO_ROOT),
            ]
        )
        self.assertEqual(rc, 0)

    def test_missing_bin_raises_smoke_error(self) -> None:
        for missing_bin in ("definitely-missing-priora-bin", str(self.tmp / "missing-priora")):
            with self.subTest(bin=missing_bin):
                ns = argparse.Namespace(
                    tag="v0.1.7",
                    archive=None,
                    sha256=None,
                    bin=missing_bin,
                    fixtures_dir=REPO_ROOT,
                    tap_formula=None,
                    macos_sha256=None,
                    linux_sha256=None,
                )
                with self.assertRaises(SMOKE.SmokeError):
                    SMOKE.run_smoke(ns)

    def test_workflow_structure_pins_and_line_caps(self) -> None:
        workflow_text = WORKFLOW_PATH.read_text(encoding="utf-8")
        script_text = SCRIPT_PATH.read_text(encoding="utf-8")
        self.assertLessEqual(len(workflow_text.splitlines()), 1500)
        self.assertLessEqual(len(script_text.splitlines()), 1500)
        self.assertIn("types: [published]", workflow_text)
        self.assertIn("workflow_dispatch:", workflow_text)
        self.assertIn("ubuntu-latest", workflow_text)
        self.assertIn("macos-15", workflow_text)
        self.assertNotIn("macos-14", workflow_text)
        self.assertIn("contents: read", workflow_text)
        self.assertNotIn("contents: write", workflow_text)
        self.assertNotIn("secrets.RELEASE_", workflow_text)
        self.assertNotIn("secrets.HOMEBREW_", workflow_text)
        self.assertNotIn("secrets.PRIORA_", workflow_text)

        uses_refs = re.findall(r"uses:\s*([^\s#]+)", workflow_text)
        self.assertGreater(len(uses_refs), 0)
        for ref in uses_refs:
            self.assertRegex(
                ref,
                r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+@[0-9a-f]{40}$",
                f"action not pinned to 40-hex SHA: {ref}",
            )


if __name__ == "__main__":
    unittest.main()
