import fs from 'node:fs';
import path from 'node:path';

export function canonicalPath(target) {
  const resolved = path.resolve(target);
  let current = resolved;
  const suffix = [];
  while (!fs.existsSync(current)) {
    const parent = path.dirname(current);
    if (parent === current) {
      break;
    }
    suffix.unshift(path.basename(current));
    current = parent;
  }
  let base = current;
  try {
    base = fs.realpathSync(current);
  } catch {
    // Keep the resolved path if it cannot be canonicalized.
  }
  return suffix.length > 0 ? path.join(base, ...suffix) : base;
}

function isInsideOrSame(parent, child) {
  const relative = path.relative(parent, child);
  return relative === '' || (!relative.startsWith('..') && !path.isAbsolute(relative));
}

export function assertSafeOutputDirectory(outputPath, npmRoot) {
  const sourceRoot = canonicalPath(npmRoot);
  const output = canonicalPath(outputPath);
  const overlaps = isInsideOrSame(sourceRoot, output) || isInsideOrSame(output, sourceRoot);
  if (overlaps) {
    throw new Error(
      `refusing to use output directory ${outputPath}: it must not overlap the npm source directory ${npmRoot}`,
    );
  }
  if (fs.existsSync(outputPath) && !fs.statSync(outputPath).isDirectory()) {
    throw new Error(`output path exists and is not a directory: ${outputPath}`);
  }
}

export function resolveBinaryInput(binary, outputPath, platform) {
  if (!binary) {
    throw new Error(`--binary is required for --platform ${platform}`);
  }
  const binaryPath = path.resolve(binary);
  let stat;
  try {
    stat = fs.statSync(binaryPath);
  } catch (error) {
    if (error && error.code === 'ENOENT') {
      throw new Error(`binary does not exist: ${binaryPath}`);
    }
    throw new Error(`cannot access binary ${binaryPath}: ${error.message}`);
  }
  if (!stat.isFile()) {
    throw new Error(`binary is not a file: ${binaryPath}`);
  }
  if (isInsideOrSame(canonicalPath(outputPath), canonicalPath(binaryPath))) {
    throw new Error(`--binary must not be inside --output: ${binaryPath}`);
  }
  return binaryPath;
}
