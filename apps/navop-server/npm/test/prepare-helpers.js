'use strict';

const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const npmRoot = path.resolve(__dirname, '..');
const isWindows = process.platform === 'win32';
const VERSION = '0.29.0-beta.2';
const APACHE_TEXT = 'Apache License 2.0\n';
const NAVOP_TEXT = 'Navop License\n';

function tempDir() {
  return fs.mkdtempSync(path.join(os.tmpdir(), 'navop-mcp-server-prepare-'));
}

function writeRepositoryMetadata(repositoryRoot, options = {}) {
  const version = options.version || VERSION;
  const serverDir = path.join(repositoryRoot, 'apps', 'navop-server');
  fs.mkdirSync(serverDir, { recursive: true });
  fs.writeFileSync(
    path.join(serverDir, 'Cargo.toml'),
    ['[package]', 'name = "navop-server"', `version = "${version}"`, ''].join('\n'),
  );
  fs.writeFileSync(path.join(repositoryRoot, 'LICENSE-APACHE'), options.apache || APACHE_TEXT);
  fs.writeFileSync(path.join(repositoryRoot, 'NAVOP_LICENSE'), options.navop || NAVOP_TEXT);
}

function copySource() {
  const repositoryRoot = tempDir();
  const npmDir = path.join(repositoryRoot, 'apps', 'navop-server', 'npm');
  fs.cpSync(npmRoot, npmDir, {
    recursive: true,
    filter: (source) => !source.split(path.sep).includes('node_modules'),
  });
  writeRepositoryMetadata(repositoryRoot);
  return { repositoryRoot, npmDir };
}

function runPrepare(npmDir, args) {
  return spawnSync(process.execPath, [path.join(npmDir, 'prepare.mjs'), ...args], {
    cwd: npmDir,
    encoding: 'utf8',
  });
}

function readJson(file) {
  return JSON.parse(fs.readFileSync(file, 'utf8'));
}

function writeJson(file, value) {
  fs.writeFileSync(file, `${JSON.stringify(value, null, 2)}\n`);
}

function mutateJson(file, callback) {
  const value = readJson(file);
  callback(value);
  writeJson(file, value);
}

function createBinary(contents, name = 'built-navop-server') {
  const dir = tempDir();
  const binary = path.join(dir, name);
  fs.writeFileSync(binary, contents);
  fs.chmodSync(binary, 0o644);
  return binary;
}

function createSentinelOutput() {
  const output = path.join(tempDir(), 'existing-output');
  fs.mkdirSync(output, { recursive: true });
  fs.writeFileSync(path.join(output, 'sentinel.txt'), 'keep-me');
  return output;
}

module.exports = {
  APACHE_TEXT,
  NAVOP_TEXT,
  VERSION,
  copySource,
  createBinary,
  createSentinelOutput,
  isWindows,
  mutateJson,
  npmRoot,
  readJson,
  runPrepare,
  tempDir,
  writeJson,
  writeRepositoryMetadata,
};
