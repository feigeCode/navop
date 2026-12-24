'use strict';

const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const npmRoot = path.resolve(__dirname, '..');
const launcher = path.join(npmRoot, 'bin', 'navop-server.js');
const isWindows = process.platform === 'win32';

function tempDir() {
  return fs.mkdtempSync(path.join(os.tmpdir(), 'navop-mcp-server-launcher-'));
}

function cleanEnv(extra = {}) {
  const env = { ...process.env };
  delete env.NAVOP_MCP_SERVER_BINARY;
  delete env.NAVOP_DATA_DIR;
  delete env.NAVOP_MASTER_KEY_FILE;
  Object.assign(env, extra);
  return env;
}

function writeExecutable(file, contents) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, contents);
  fs.chmodSync(file, 0o755);
  return file;
}

function writeFakeBinary(dir, body, name = 'fake-navop-server') {
  if (isWindows) {
    throw new Error('POSIX test helper used on Windows');
  }
  return writeExecutable(
    path.join(dir, name),
    `#!/usr/bin/env node\n'use strict';\n${body}\n`,
  );
}

function platformKey() {
  const arch = process.arch === 'ia32' ? 'x86' : process.arch;
  return `${process.platform}-${arch}`;
}

function copyLauncher(dir) {
  const binDir = path.join(dir, 'bin');
  const copiedLauncher = path.join(binDir, 'navop-server.js');
  fs.mkdirSync(binDir, { recursive: true });
  fs.copyFileSync(launcher, copiedLauncher);
  fs.chmodSync(copiedLauncher, 0o755);
  return copiedLauncher;
}

function waitForFile(file, timeoutMs = 5000) {
  const deadline = Date.now() + timeoutMs;
  return new Promise((resolve, reject) => {
    const check = () => {
      if (fs.existsSync(file)) {
        resolve();
        return;
      }
      if (Date.now() > deadline) {
        reject(new Error(`timed out waiting for ${file}`));
        return;
      }
      setTimeout(check, 20);
    };
    check();
  });
}

module.exports = {
  cleanEnv,
  copyLauncher,
  isWindows,
  launcher,
  npmRoot,
  platformKey,
  tempDir,
  waitForFile,
  writeExecutable,
  writeFakeBinary,
};
