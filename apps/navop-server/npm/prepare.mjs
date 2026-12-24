#!/usr/bin/env node
/*
 * Prepare clean npm staging directories for @navop/mcp-server.
 *
 * Usage (run from this npm directory or pass paths explicitly):
 *
 *   # Validate all versions and stage the root package for `npm pack` / `npm publish`.
 *   # This does not need a binary because the root package contains only the Node launcher.
 *   node prepare.mjs --platform root --output /path/to/output/root
 *
 *   # Validate all versions and stage one platform package with its Rust binary.
 *   # The binary is copied to bin/navop-server (or bin/navop-server.exe on Windows).
 *   node prepare.mjs \
 *     --platform linux-x64 \
 *     --binary /path/to/target/release/navop-server \
 *     --output /path/to/output/linux-x64
 *
 *   # Optional: override the repository root used for Cargo.toml and license files.
 *   node prepare.mjs --platform root --output /stage/root --repository-root /path/to/repo
 *
 * Supported platforms:
 *   root, darwin-arm64, darwin-x64, linux-x64, linux-arm64, win32-x64, win32-x86
 *
 * Validation checks, all completed before touching --output:
 *   - root package name, version, license, bin and files entries are valid
 *   - every platform package name/version/license/os/cpu/files matches this source
 *   - every platform package version equals the root version
 *   - root optionalDependencies pin each platform package to that exact version
 *   - apps/navop-server/Cargo.toml [package] version equals the npm root version
 *   - LICENSE-APACHE and NAVOP_LICENSE exist in the repository root
 *   - required staged source files (package.json, launcher, README, binary) exist
 *
 * Repository root defaults to three parent directories above this npm package
 * (apps/navop-server/npm -> repository root).
 *
 * Output directory behavior:
 *   - --output is cleaned (removed and recreated) only after validation succeeds.
 *   - It must not overlap the source npm directory; this guards against deleting source files.
 *   - Root staging contains package.json, bin/navop-server.js, README.md,
 *     LICENSE-APACHE and NAVOP_LICENSE.
 *   - Platform staging contains package.json, bin/navop-server[.exe],
 *     LICENSE-APACHE and NAVOP_LICENSE.
 *
 * Typical release flow:
 *   for each platform: node prepare.mjs --platform "$p" --binary ... --output "$stage/$p"
 *                      (cd "$stage/$p" && npm pack / npm publish)
 *   finally:           node prepare.mjs --platform root --output "$stage/root"
 *                      (cd "$stage/root" && npm pack / npm publish)
 */
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { USAGE } from './lib/prepare/constants.mjs';
import { prepare } from './lib/prepare/stage.mjs';

const OPTION_NAMES = {
  platform: 'platform',
  binary: 'binary',
  output: 'output',
  'repository-root': 'repositoryRoot',
};

function parseArgs(argv) {
  const options = {};
  for (let index = 0; index < argv.length; index += 1) {
    const argument = argv[index];
    if (argument === '--help' || argument === '-h') {
      options.help = true;
      continue;
    }
    const match = /^--(platform|binary|output|repository-root)(?:=(.*))?$/.exec(argument);
    if (!match) {
      throw new Error(`unknown argument "${argument}". ${USAGE}`);
    }
    let value = match[2];
    if (value === undefined) {
      if (index + 1 >= argv.length) {
        throw new Error(`missing value for --${match[1]}`);
      }
      value = argv[index + 1];
      index += 1;
    }
    if (value.length === 0) {
      throw new Error(`empty value for --${match[1]}`);
    }
    options[OPTION_NAMES[match[1]]] = value;
  }
  return options;
}

function main() {
  try {
    const options = parseArgs(process.argv.slice(2));
    if (options.help) {
      process.stdout.write(`${USAGE}\n`);
      return;
    }
    const result = prepare(options);
    process.stdout.write(
      `Prepared ${result.platform} staging at ${result.output} (version ${result.version})\n`,
    );
  } catch (error) {
    process.stderr.write(`prepare: ${error.message}\n`);
    process.exitCode = 1;
  }
}

function isMainModule() {
  if (!process.argv[1]) {
    return false;
  }
  try {
    return fs.realpathSync(process.argv[1]) === fs.realpathSync(fileURLToPath(import.meta.url));
  } catch {
    return path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url));
  }
}

if (isMainModule()) {
  main();
}
