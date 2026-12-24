'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const {
  copySource,
  createSentinelOutput,
  mutateJson,
  runPrepare,
  tempDir,
} = require('./prepare-helpers');

function assertOutputUntouched(output) {
  assert.equal(fs.readFileSync(path.join(output, 'sentinel.txt'), 'utf8'), 'keep-me');
  assert.equal(fs.existsSync(path.join(output, 'package.json')), false);
}

test('rejects a platform package whose version differs from root', () => {
  const { npmDir } = copySource();
  mutateJson(path.join(npmDir, 'platforms', 'linux-x64', 'package.json'), (pkg) => {
    pkg.version = '9.9.9';
  });
  const output = path.join(tempDir(), 'rejected-out');

  const result = runPrepare(npmDir, ['--platform', 'root', '--output', output]);
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /version/i);
  assert.match(result.stderr, /linux-x64/);
  assert.equal(fs.existsSync(output), false);
});

test('rejects a non-exact optional dependency version', () => {
  const { npmDir } = copySource();
  mutateJson(path.join(npmDir, 'package.json'), (pkg) => {
    pkg.optionalDependencies['@navop/mcp-server-linux-arm64'] = '^0.29.0-beta.2';
  });
  const output = path.join(tempDir(), 'rejected-dep-out');

  const result = runPrepare(npmDir, ['--platform', 'root', '--output', output]);
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /exact version/i);
  assert.match(result.stderr, /linux-arm64/);
  assert.equal(fs.existsSync(output), false);
});

test('rejects missing repository provenance metadata before modifying output', () => {
  for (const relative of ['package.json', 'platforms/linux-x64/package.json']) {
    const { npmDir } = copySource();
    mutateJson(path.join(npmDir, relative), (pkg) => {
      delete pkg.repository;
    });
    const output = createSentinelOutput();

    const result = runPrepare(npmDir, ['--platform', 'root', '--output', output]);
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, /repository/i);
    assertOutputUntouched(output);
  }
});

test('rejects a Cargo version mismatch before modifying output', () => {
  const { npmDir, repositoryRoot } = copySource();
  const cargoFile = path.join(repositoryRoot, 'apps', 'navop-server', 'Cargo.toml');
  fs.writeFileSync(
    cargoFile,
    ['[package]', 'name = "navop-server"', 'version = "9.9.9"', ''].join('\n'),
  );
  const output = createSentinelOutput();

  const result = runPrepare(npmDir, ['--platform', 'root', '--output', output]);
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /Cargo/i);
  assert.match(result.stderr, /9\.9\.9/);
  assertOutputUntouched(output);
});

test('rejects missing license files before modifying output', () => {
  for (const licenseName of ['LICENSE-APACHE', 'NAVOP_LICENSE']) {
    const { npmDir, repositoryRoot } = copySource();
    fs.rmSync(path.join(repositoryRoot, licenseName));
    const output = createSentinelOutput();

    const result = runPrepare(npmDir, ['--platform', 'root', '--output', output]);
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, new RegExp(licenseName));
    assertOutputUntouched(output);
  }
});

test('rejects license metadata mismatches', () => {
  const { npmDir } = copySource();
  mutateJson(path.join(npmDir, 'platforms', 'darwin-arm64', 'package.json'), (pkg) => {
    pkg.license = 'MIT';
    pkg.files = ['bin/'];
  });
  const output = path.join(tempDir(), 'bad-license-meta-out');

  const result = runPrepare(npmDir, ['--platform', 'root', '--output', output]);
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /license/);
  assert.match(result.stderr, /LICENSE-APACHE/);
  assert.equal(fs.existsSync(output), false);
});

test('rejects a missing root README before modifying output', () => {
  const { npmDir } = copySource();
  fs.rmSync(path.join(npmDir, 'README.md'));
  const output = createSentinelOutput();

  const result = runPrepare(npmDir, ['--platform', 'root', '--output', output]);
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /README\.md/);
  assertOutputUntouched(output);
});

test('rejects a missing launcher source before modifying output', () => {
  const { npmDir } = copySource();
  const output = createSentinelOutput();
  fs.rmSync(path.join(npmDir, 'bin', 'navop-server.js'));

  const result = runPrepare(npmDir, ['--platform', 'root', '--output', output]);
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /launcher/);
  assertOutputUntouched(output);
});

test('rejects an unknown platform and a missing binary', () => {
  const { npmDir } = copySource();
  const output = path.join(tempDir(), 'out');

  let result = runPrepare(npmDir, ['--platform', 'plan9-x64', '--output', output]);
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /platform/i);

  result = runPrepare(npmDir, ['--platform', 'linux-x64', '--output', output]);
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /--binary/);
});

test('refuses an output directory that contains or overlaps the source package', () => {
  const { npmDir } = copySource();
  const repositoryRoot = path.dirname(path.dirname(path.dirname(npmDir)));
  let result = runPrepare(npmDir, [
    '--platform', 'root', '--output', repositoryRoot,
  ]);
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /output directory/i);
  assert.ok(fs.existsSync(path.join(npmDir, 'prepare.mjs')));

  const nestedOutput = path.join(npmDir, 'staging-out');
  result = runPrepare(npmDir, ['--platform', 'root', '--output', nestedOutput]);
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /output directory/i);
  assert.equal(fs.existsSync(nestedOutput), false);
});
