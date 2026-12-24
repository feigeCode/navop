#!/usr/bin/env node
'use strict';

const { spawn } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');

const PACKAGE_PREFIX = '@navop/mcp-server';
const FORWARDED_SIGNALS = ['SIGINT', 'SIGTERM', 'SIGHUP'];

const PLATFORM_PACKAGES = {
  'darwin-arm64': 'darwin-arm64',
  'darwin-x64': 'darwin-x64',
  'linux-arm64': 'linux-arm64',
  'linux-x64': 'linux-x64',
  'win32-ia32': 'win32-x86',
  'win32-x64': 'win32-x64',
};

function platformKey(platform, arch) {
  const key = `${platform}-${arch}`;
  const mapped = PLATFORM_PACKAGES[key];
  if (!mapped) {
    const supported = [...new Set(Object.values(PLATFORM_PACKAGES))].join(', ');
    throw new Error(
      `unsupported platform "${key}". Supported platforms: ${supported}. ` +
        'Set NAVOP_MCP_SERVER_BINARY to a navop-server binary for other platforms.',
    );
  }
  return mapped;
}

function assertExecutable(binary, source) {
  let stat;
  try {
    stat = fs.statSync(binary);
  } catch (error) {
    if (error && error.code === 'ENOENT') {
      throw new Error(`${source} binary does not exist: ${binary}`);
    }
    throw new Error(`cannot access ${source} binary ${binary}: ${error.message}`);
  }
  if (!stat.isFile()) {
    throw new Error(`${source} binary is not a file: ${binary}`);
  }
  if (process.platform !== 'win32') {
    try {
      fs.accessSync(binary, fs.constants.X_OK);
    } catch {
      throw new Error(`${source} binary is not executable: ${binary} (run chmod +x or reinstall the package)`);
    }
  }
}

function resolveBinary(env = process.env) {
  const override = env.NAVOP_MCP_SERVER_BINARY;
  if (typeof override === 'string' && override !== '') {
    const looksLikePath =
      override.includes('/') || override.includes('\\') || path.isAbsolute(override);
    if (looksLikePath || fs.existsSync(override)) {
      assertExecutable(override, 'NAVOP_MCP_SERVER_BINARY');
    }
    return override;
  }

  const key = platformKey(process.platform, process.arch);
  const packageName = `${PACKAGE_PREFIX}-${key}`;
  let packageJsonPath;
  try {
    packageJsonPath = require.resolve(`${packageName}/package.json`);
  } catch (error) {
    if (error && error.code === 'MODULE_NOT_FOUND') {
      throw new Error(
        `platform package "${packageName}" is not installed for ${process.platform}-${process.arch}. ` +
          'Reinstall @navop/mcp-server or set NAVOP_MCP_SERVER_BINARY to a navop-server binary.',
      );
    }
    throw new Error(`failed to resolve platform package "${packageName}": ${error.message}`);
  }

  const binaryName = process.platform === 'win32' ? 'navop-server.exe' : 'navop-server';
  const binary = path.join(path.dirname(packageJsonPath), 'bin', binaryName);
  assertExecutable(binary, `platform package "${packageName}"`);
  return binary;
}

function formatSpawnError(binary, error) {
  if (error && error.code === 'ENOENT') {
    return `${binary} does not exist or was not found on PATH`;
  }
  if (error && error.code === 'EACCES') {
    return `binary is not executable: ${binary}`;
  }
  return `failed to start ${binary}: ${error ? error.message : 'unknown error'}`;
}

function fail(message) {
  process.stderr.write(`navop-server: ${message}\n`);
  process.exitCode = 1;
}

function startSignalForwarding(child, state) {
  const signalHandlers = new Map();
  for (const signal of FORWARDED_SIGNALS) {
    const handler = () => {
      if (state.finished || child.exitCode !== null || child.signalCode !== null) {
        return;
      }
      try {
        child.kill(signal);
      } catch {
        // The child may have exited between the state check and kill().
      }
    };
    signalHandlers.set(signal, handler);
    try {
      process.on(signal, handler);
    } catch {
      // Some signals are not available on every platform.
    }
  }
  return () => {
    for (const [signal, handler] of signalHandlers) {
      process.removeListener(signal, handler);
    }
  };
}

function attachChildLifecycle(child, binary, cleanup, state) {
  child.once('error', (error) => {
    if (state.finished) {
      return;
    }
    state.finished = true;
    cleanup();
    fail(formatSpawnError(binary, error));
  });
  child.once('exit', (code, signal) => {
    if (state.finished) {
      return;
    }
    state.finished = true;
    cleanup();
    if (signal) {
      try {
        process.kill(process.pid, signal);
      } catch {
        process.exitCode = 1;
      }
      return;
    }
    process.exitCode = code === null ? 1 : code;
  });
}

function main() {
  let binary;
  try {
    binary = resolveBinary();
  } catch (error) {
    fail(error.message);
    return;
  }

  const userArgs = process.argv.slice(2);
  const args = userArgs.length === 0 ? ['mcp', '--stdio'] : userArgs;

  let child;
  try {
    child = spawn(binary, args, {
      stdio: 'inherit',
      env: process.env,
    });
  } catch (error) {
    fail(formatSpawnError(binary, error));
    return;
  }

  const state = { finished: false };
  const cleanup = startSignalForwarding(child, state);
  attachChildLifecycle(child, binary, cleanup, state);
}

main();
