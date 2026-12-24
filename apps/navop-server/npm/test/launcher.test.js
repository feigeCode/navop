'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { spawn, spawnSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const {
  cleanEnv,
  isWindows,
  launcher,
  tempDir,
  waitForFile,
  writeFakeBinary,
} = require('./launcher-helpers');

function runLauncher(args, env, options = {}) {
  return spawnSync(process.execPath, [launcher, ...args], {
    env,
    encoding: 'utf8',
    ...options,
  });
}

test('no arguments runs mcp --stdio', { skip: isWindows }, () => {
  const dir = tempDir();
  const argsFile = path.join(dir, 'args.json');
  const fake = writeFakeBinary(
    dir,
    "require('node:fs').writeFileSync(process.env.FAKE_ARGS_FILE, JSON.stringify(process.argv.slice(2)));",
  );
  const result = runLauncher([], cleanEnv({
    NAVOP_MCP_SERVER_BINARY: fake,
    FAKE_ARGS_FILE: argsFile,
  }));
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, '');
  assert.deepEqual(JSON.parse(fs.readFileSync(argsFile, 'utf8')), ['mcp', '--stdio']);
});

test('arguments are forwarded unchanged', { skip: isWindows }, () => {
  const dir = tempDir();
  const argsFile = path.join(dir, 'args.json');
  const fake = writeFakeBinary(
    dir,
    "require('node:fs').writeFileSync(process.env.FAKE_ARGS_FILE, JSON.stringify(process.argv.slice(2)));",
  );
  const expected = [
    '--data-dir',
    path.join(dir, 'profile with spaces'),
    'init',
    '--json',
    '{"a":1}',
    '',
    '--force',
  ];
  const result = runLauncher(expected, cleanEnv({
    NAVOP_MCP_SERVER_BINARY: fake,
    FAKE_ARGS_FILE: argsFile,
  }));
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(JSON.parse(fs.readFileSync(argsFile, 'utf8')), expected);
});

test('inherits NAVOP_DATA_DIR without setting or modifying it', { skip: isWindows }, () => {
  const dir = tempDir();
  const resultFile = path.join(dir, 'env.json');
  const fake = writeFakeBinary(
    dir,
    [
      "require('node:fs').writeFileSync(process.env.FAKE_RESULT_FILE, JSON.stringify({",
      '  dataDir: process.env.NAVOP_DATA_DIR === undefined ? null : process.env.NAVOP_DATA_DIR,',
      '  masterKey: process.env.NAVOP_MASTER_KEY_FILE === undefined ? null : process.env.NAVOP_MASTER_KEY_FILE',
      '}));',
    ].join('\n'),
  );

  let result = runLauncher([], cleanEnv({
    NAVOP_MCP_SERVER_BINARY: fake,
    FAKE_RESULT_FILE: resultFile,
  }));
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(JSON.parse(fs.readFileSync(resultFile, 'utf8')), {
    dataDir: null,
    masterKey: null,
  });

  result = runLauncher([], cleanEnv({
    NAVOP_MCP_SERVER_BINARY: fake,
    FAKE_RESULT_FILE: resultFile,
    NAVOP_DATA_DIR: path.join(dir, 'custom-profile'),
    NAVOP_MASTER_KEY_FILE: '/run/secrets/navop-master-key',
  }));
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(JSON.parse(fs.readFileSync(resultFile, 'utf8')), {
    dataDir: path.join(dir, 'custom-profile'),
    masterKey: '/run/secrets/navop-master-key',
  });
});

test('stdio is inherited between child and caller', { skip: isWindows }, () => {
  const dir = tempDir();
  const fake = writeFakeBinary(
    dir,
    [
      "process.stdin.setEncoding('utf8');",
      "let input = '';",
      "process.stdin.on('data', (chunk) => { input += chunk; });",
      "process.stdin.on('end', () => {",
      "  process.stdout.write('stdout:' + input);",
      "  process.stderr.write('stderr:marker\\n');",
      '});',
    ].join('\n'),
  );
  const result = runLauncher([], cleanEnv({ NAVOP_MCP_SERVER_BINARY: fake }), {
    input: 'ping\n',
  });
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, 'stdout:ping\n');
  assert.equal(result.stderr, 'stderr:marker\n');
});

test('propagates child exit code', { skip: isWindows }, () => {
  const dir = tempDir();
  const fake = writeFakeBinary(dir, 'process.exit(7);');
  const result = runLauncher([], cleanEnv({ NAVOP_MCP_SERVER_BINARY: fake }));
  assert.equal(result.status, 7);
  assert.equal(result.stdout, '');
});

test('propagates child terminating signal', { skip: isWindows }, () => {
  const dir = tempDir();
  const fake = writeFakeBinary(dir, "process.kill(process.pid, 'SIGTERM');");
  const result = runLauncher([], cleanEnv({ NAVOP_MCP_SERVER_BINARY: fake }));
  assert.equal(result.status, null);
  assert.equal(result.signal, 'SIGTERM');
});

test('forwards SIGTERM to the child process', { skip: isWindows, timeout: 10000 }, async () => {
  const dir = tempDir();
  const readyFile = path.join(dir, 'ready');
  const signaledFile = path.join(dir, 'signaled');
  const fake = writeFakeBinary(
    dir,
    [
      "const fs = require('node:fs');",
      'fs.writeFileSync(process.env.FAKE_READY_FILE, String(process.pid));',
      "process.on('SIGTERM', () => {",
      "  fs.writeFileSync(process.env.FAKE_SIGNALED_FILE, 'SIGTERM');",
      '  process.exit(0);',
      '});',
      'setInterval(() => {}, 1000);',
    ].join('\n'),
  );
  const child = spawn(process.execPath, [launcher], {
    env: cleanEnv({
      NAVOP_MCP_SERVER_BINARY: fake,
      FAKE_READY_FILE: readyFile,
      FAKE_SIGNALED_FILE: signaledFile,
    }),
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  try {
    await waitForFile(readyFile);
    child.kill('SIGTERM');
    const exit = await new Promise((resolve, reject) => {
      child.once('error', reject);
      child.once('exit', (code, signal) => resolve({ code, signal }));
    });
    assert.equal(exit.code, 0);
    assert.equal(exit.signal, null);
    assert.equal(fs.readFileSync(signaledFile, 'utf8'), 'SIGTERM');
  } finally {
    if (child.exitCode === null && child.signalCode === null) {
      child.kill('SIGKILL');
    }
  }
});
