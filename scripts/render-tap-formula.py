#!/usr/bin/env python3
import argparse
import re
import sys
from pathlib import Path

FORMULA_TEMPLATE = """class Priora < Formula
  desc "Collect public robotics metadata into Parquet and query it as a local graph"
  homepage "https://github.com/edgesentry/priora"
  license "Apache-2.0"

  on_macos do
    on_arm do
      url "MACOS_URL_PLACEHOLDER"
      sha256 "MACOS_SHA_PLACEHOLDER"
    end
  end

  on_linux do
    on_intel do
      url "LINUX_URL_PLACEHOLDER"
      sha256 "LINUX_SHA_PLACEHOLDER"
    end
  end

  def install
    bin.install "priora"
  end

  test do
    help = shell_output("#{bin}/priora --help")
    assert_match "schema", help
    assert_match "query", help
  end
end
"""

README_ROW = (
    "| [`priora`](Formula/priora.rb) | "
    "Collect public robotics metadata into Parquet and query it as a local graph "
    "([priora](https://github.com/edgesentry/priora)) |\n"
)

SHA256_RE = re.compile(r"^[0-9a-fA-F]{64}$")
VERSION_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+(?:[.-][0-9A-Za-z.-]+)?$")


def die(message: str) -> None:
    sys.exit(f"error: {message}")


def require_sha256(value: str, label: str) -> str:
    if not SHA256_RE.fullmatch(value):
        die(f"{label} must be a 64-character hex sha256, got {value!r}")
    return value


def require_url(value: str, label: str) -> str:
    if not value.startswith("https://"):
        die(f"{label} must be an https URL, got {value!r}")
    return value


def render_formula(
    *,
    macos_url: str,
    macos_sha256: str,
    linux_url: str,
    linux_sha256: str,
) -> str:
    replacements = {
        "MACOS_URL_PLACEHOLDER": macos_url,
        "MACOS_SHA_PLACEHOLDER": macos_sha256,
        "LINUX_URL_PLACEHOLDER": linux_url,
        "LINUX_SHA_PLACEHOLDER": linux_sha256,
    }
    text = FORMULA_TEMPLATE
    for placeholder, value in replacements.items():
        count = text.count(placeholder)
        if count != 1:
            die(f"expected exactly one {placeholder} in the formula template, found {count}")
        text = text.replace(placeholder, value)
    if "PLACEHOLDER" in text:
        die("unreplaced placeholder left in the formula")
    if re.search(r'depends_on\s+"rust"', text):
        die("rendered formula must not depend on rust")
    return text


def plan_readme_row(path: Path) -> tuple[str, str]:
    """Return (status, new_text) without writing."""
    if not path.is_file():
        die(f"README not found: {path}")
    text = path.read_text(encoding="utf-8")
    if re.search(r"\[`priora`\]|\(Formula/priora\.rb\)", text):
        return "unchanged", text
    matches = list(re.finditer(r"(^\| \[`ontographia`\].*\n)", text, flags=re.M))
    if len(matches) != 1:
        die(f"expected exactly one ontographia table row in {path}, found {len(matches)}")
    match = matches[0]
    return "inserted", text[: match.end()] + README_ROW + text[match.end() :]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=(
            "Write a binary Homebrew formula for priora and ensure the tap README "
            "has one priora table row after ontographia."
        )
    )
    parser.add_argument("--formula", required=True, type=Path, help="Path to Formula/priora.rb")
    parser.add_argument("--readme", required=True, type=Path, help="Path to the tap README.md")
    parser.add_argument("--version", required=True, help="Package version without a v prefix")
    parser.add_argument("--macos-url", required=True, help="macOS Apple Silicon archive URL")
    parser.add_argument("--macos-sha256", required=True, help="sha256 of the macOS archive")
    parser.add_argument("--linux-url", required=True, help="Linux x86_64 archive URL")
    parser.add_argument("--linux-sha256", required=True, help="sha256 of the Linux archive")
    args = parser.parse_args(argv)

    version = args.version
    if version.startswith("v"):
        die(f"version must not start with v (got {version}); pass 0.1.0, not v0.1.0")
    if not VERSION_RE.fullmatch(version):
        die(f"invalid version: {version}")

    macos_url = require_url(args.macos_url, "macos url")
    linux_url = require_url(args.linux_url, "linux url")
    macos_sha = require_sha256(args.macos_sha256, "macos sha256")
    linux_sha = require_sha256(args.linux_sha256, "linux sha256")
    if macos_sha == linux_sha:
        die("macos and linux sha256 values must differ")

    readme_status, readme_text = plan_readme_row(args.readme)
    formula = render_formula(
        macos_url=macos_url,
        macos_sha256=macos_sha,
        linux_url=linux_url,
        linux_sha256=linux_sha,
    )
    args.formula.parent.mkdir(parents=True, exist_ok=True)
    args.formula.write_text(formula, encoding="utf-8")
    args.readme.write_text(readme_text, encoding="utf-8")
    print(f"wrote {args.formula}")
    print(f"readme {readme_status}")
    print(f"version {version}")
    print(f"macos {macos_url} sha256 {macos_sha}")
    print(f"linux {linux_url} sha256 {linux_sha}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
