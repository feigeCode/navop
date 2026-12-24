'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const {
  cleanEnv,
  copyLauncher,
  isWindows,
  launcher,
  platformKey,
  tempDir,
  writeExecutable,
} = require('./launcher-helpers');

test('launcher is an executable CommonJS script', () => {
  assert.match(fs.readFileSync(launcher, 'utf8'), /^#!\/usr\/bin\/env node\n/);
  if (!isWindows) {
    assert.notEqual(fs.statSync(launcher).mode & 0o111, 0);
  }
});

test('reports a missing platform package clearly', () => {
  const dir = tempDir();
  const copiedLauncher = copyLauncher(dir);
  const result = spawnSync(process.execPath, [copiedLauncher], {
    env: cleanEnv(),
    encoding: 'utf8',
  });
  assert.equal(result.status, 1);
  assert.equal(result.stdout, '');
  assert.match(result.stderr, /^navop-server: /);
  assert.match(result.stderr, new RegExp(`@navop/mcp-server-${platformKey()}`));
  assert.match(result.stderr, /NAVOP_MCP_SERVER_BINARY/);
});

test('reports a non-executable binary clearly', { skip: isWindows }, () => {
  const dir = tempDir();
  const binary = path.join(dir, 'not-executable');
  fs.writeFileSync(binary, '#!/bin/sh\nexit 0\n');
  fs.chmodSync(binary, 0o644);
  const result = spawnSync(process.execPath, [launcher], {
    env: cleanEnv({ NAVOP_MCP_SERVER_BINARY: binary }),
    encoding: 'utf8',
  });
  assert.equal(result.status, 1);
  assert.equal(result.stdout, '');
  assert.match(result.stderr, /^navop-server: /);
  assert.match(result.stderr, /not executable/i);
  assert.ok(result.stderr.includes(binary));
});

test('reports a missing override binary clearly', () => {
  const dir = tempDir();
  const binary = path.join(dir, 'missing-binary');
  const result = spawnSync(process.execPath, [launcher], {
    env: cleanEnv({ NAVOP_MCP_SERVER_BINARY: binary }),
    encoding: 'utf8',
  });
  assert.equal(result.status, 1);
  assert.equal(result.stdout, '');
  assert.match(result.stderr, /^navop-server: /);
  assert.match(result.stderr, /does not exist/i);
  assert.ok(result.stderr.includes(binary));
});

test(
  'resolves the platform binary from optionalDependencies layout',
  { skip: isWindows },
  () => {
    const dir = tempDir();
    const copiedLauncher = copyLauncher(dir);
    const packageDir = path.join(dir, 'node_modules', '@navop', `mcp-server-${platformKey()}`);
    fs.mkdirSync(path.join(packageDir, 'bin'), { recursive: true });
    fs.writeFileSync(
      path.join(packageDir, 'package.json'),
      JSON.stringify({ name: `@navop/mcp-server-${platformKey()}`, version: '0.29.0-beta.2' }),
    );
    const argsFile = path.join(dir, 'args.json');
    writeExecutable(
      path.join(packageDir, 'bin', 'navop-server'),
      [
        '#!/usr/bin/env node',
        "'use strict';",
        `require('node:fs').writeFileSync(${JSON.stringify(argsFile)}, JSON.stringify(process.argv.slice(2)));`,
        '',
      ].join('\n'),
    );

    const result = spawnSync(process.execPath, [copiedLauncher], {
      env: cleanEnv(),
      encoding: 'utf8',
    });
    assert.equal(result.status, 0, result.stderr);
    assert.equal(result.stdout, '');
    assert.deepEqual(JSON.parse(fs.readFileSync(argsFile, 'utf8')), ['mcp', '--stdio']);
  },
);
