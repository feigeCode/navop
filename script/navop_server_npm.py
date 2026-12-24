#!/usr/bin/env python3
"""Synchronize navop-server Cargo releases with the npm package manifests."""

from __future__ import annotations

import argparse
import json
from pathlib import Path

NPM_ROOT = Path("apps/navop-server/npm")
PLATFORMS = (
    "darwin-arm64",
    "darwin-x64",
    "linux-x64",
    "linux-arm64",
    "win32-x64",
    "win32-x86",
)


class NpmVersionError(Exception):
    """Raised when npm package versions are incomplete or inconsistent."""


def package_path(root: Path, platform: str | None = None) -> Path:
    path = root / NPM_ROOT
    if platform:
        path = path / "platforms" / platform
    return path / "package.json"


def read_package(root: Path, platform: str | None = None) -> dict:
    path = package_path(root, platform)
    try:
        package = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        raise NpmVersionError(f"cannot read {path}: {error}") from error
    if not isinstance(package, dict):
        raise NpmVersionError(f"{path} must contain a JSON object")
    return package


def write_package(root: Path, package: dict, platform: str | None = None) -> None:
    path = package_path(root, platform)
    path.write_text(f"{json.dumps(package, indent=2)}\n", encoding="utf-8")


def sync_versions(root: Path, version: str) -> None:
    if not version:
        raise NpmVersionError("version must not be empty")
    root = root.resolve()
    root_package = read_package(root)
    current_version = root_package.get("version")
    if not isinstance(current_version, str) or not current_version:
        raise NpmVersionError("current root npm version must be a non-empty string")
    verify_versions(root, current_version)
    platform_packages = {name: read_package(root, name) for name in PLATFORMS}

    root_package["version"] = version
    optional = root_package.get("optionalDependencies", {})
    for platform in PLATFORMS:
        name = f"@navop/mcp-server-{platform}"
        optional[name] = version
        platform_packages[platform]["version"] = version
    root_package["optionalDependencies"] = optional

    write_package(root, root_package)
    for platform, package in platform_packages.items():
        write_package(root, package, platform)
    verify_versions(root, version)


def verify_versions(root: Path, version: str) -> None:
    root = root.resolve()
    root_package = read_package(root)
    errors = []
    if root_package.get("name") != "@navop/mcp-server":
        errors.append("root npm package has an unexpected name")
    if root_package.get("version") != version:
        errors.append(f"root npm package is not version {version}")
    optional = root_package.get("optionalDependencies", {})
    if not isinstance(optional, dict):
        raise NpmVersionError("optionalDependencies must be a JSON object")
    expected_optional = {f"@navop/mcp-server-{platform}" for platform in PLATFORMS}
    unexpected = sorted(set(optional) - expected_optional)
    if unexpected:
        errors.append(f"unexpected optional dependencies: {', '.join(unexpected)}")
    for platform in PLATFORMS:
        name = f"@navop/mcp-server-{platform}"
        if optional.get(name) != version:
            errors.append(f"optional dependency {name} must be exactly {version}")
        package = read_package(root, platform)
        if package.get("name") != name:
            errors.append(f"platform package at {platform} must be named {name}")
        if package.get("version") != version:
            errors.append(f"platform package {name} is not version {version}")
    if errors:
        raise NpmVersionError("; ".join(errors))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("sync", "verify"))
    parser.add_argument("version")
    parser.add_argument("--root", type=Path, default=Path.cwd())
    arguments = parser.parse_args()
    try:
        if arguments.command == "sync":
            sync_versions(arguments.root, arguments.version)
        else:
            verify_versions(arguments.root, arguments.version)
    except NpmVersionError as error:
        parser.exit(1, f"error: {error}\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
