from __future__ import annotations

import importlib.util
import json
from pathlib import Path
import shutil
import tempfile
import unittest


SCRIPT_PATH = Path(__file__).resolve().parents[1] / "navop_server_npm.py"
SPEC = importlib.util.spec_from_file_location("navop_server_npm", SCRIPT_PATH)
assert SPEC is not None and SPEC.loader is not None
npm_versions = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(npm_versions)

REPOSITORY_ROOT = Path(__file__).resolve().parents[2]
PLATFORM_NAMES = (
    "darwin-arm64",
    "darwin-x64",
    "linux-x64",
    "linux-arm64",
    "win32-x64",
    "win32-x86",
)


class NpmVersionTests(unittest.TestCase):
    def setUp(self) -> None:
        self._temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self._temporary.cleanup)
        self.root = Path(self._temporary.name)
        source = REPOSITORY_ROOT / "apps/navop-server/npm"
        shutil.copytree(source, self.root / "apps/navop-server/npm")

    def read(self, relative: str) -> dict:
        path = self.root / "apps/navop-server/npm" / relative
        return json.loads(path.read_text(encoding="utf-8"))

    def test_sync_updates_all_package_versions(self) -> None:
        npm_versions.sync_versions(self.root, "9.8.7-beta.6")

        root = self.read("package.json")
        self.assertEqual(root["version"], "9.8.7-beta.6")
        for dependency in root["optionalDependencies"].values():
            self.assertEqual(dependency, "9.8.7-beta.6")
        for platform in PLATFORM_NAMES:
            package = self.read(f"platforms/{platform}/package.json")
            self.assertEqual(package["version"], "9.8.7-beta.6")
        npm_versions.verify_versions(self.root, "9.8.7-beta.6")

    def test_verify_rejects_a_stale_platform_package(self) -> None:
        path = self.root / "apps/navop-server/npm/platforms/linux-x64/package.json"
        package = json.loads(path.read_text(encoding="utf-8"))
        package["version"] = "0.0.1"
        path.write_text(json.dumps(package), encoding="utf-8")

        with self.assertRaises(npm_versions.NpmVersionError):
            npm_versions.verify_versions(self.root, "0.29.0-beta.2")

    def test_verify_rejects_a_stale_optional_dependency(self) -> None:
        path = self.root / "apps/navop-server/npm/package.json"
        package = json.loads(path.read_text(encoding="utf-8"))
        name = "@navop/mcp-server-linux-x64"
        package["optionalDependencies"][name] = "^0.29.0-beta.2"
        path.write_text(json.dumps(package), encoding="utf-8")

        with self.assertRaises(npm_versions.NpmVersionError):
            npm_versions.verify_versions(self.root, "0.29.0-beta.2")
    def test_verify_rejects_an_unexpected_optional_dependency(self) -> None:
        path = self.root / "apps/navop-server/npm/package.json"
        package = json.loads(path.read_text(encoding="utf-8"))
        package["optionalDependencies"]["@navop/mcp-server-unexpected"] = "0.29.0-beta.2"
        path.write_text(json.dumps(package), encoding="utf-8")

        with self.assertRaises(npm_versions.NpmVersionError):
            npm_versions.verify_versions(self.root, "0.29.0-beta.2")

    def test_verify_rejects_a_misnamed_platform_package(self) -> None:
        path = self.root / "apps/navop-server/npm/platforms/linux-x64/package.json"
        package = json.loads(path.read_text(encoding="utf-8"))
        package["name"] = "@navop/mcp-server-linux-arm64"
        path.write_text(json.dumps(package), encoding="utf-8")

        with self.assertRaises(npm_versions.NpmVersionError):
            npm_versions.verify_versions(self.root, "0.29.0-beta.2")
    def test_sync_rejects_invalid_metadata_before_writing(self) -> None:
        path = self.root / "apps/navop-server/npm/package.json"
        package = json.loads(path.read_text(encoding="utf-8"))
        package["optionalDependencies"] = []
        invalid = json.dumps(package)
        path.write_text(invalid, encoding="utf-8")

        with self.assertRaises(npm_versions.NpmVersionError):
            npm_versions.sync_versions(self.root, "9.8.7")
        self.assertEqual(path.read_text(encoding="utf-8"), invalid)


if __name__ == "__main__":
    unittest.main()
