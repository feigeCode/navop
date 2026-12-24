import fs from 'node:fs';
import path from 'node:path';
import { LICENSE_FILES, NPM_ROOT, PLATFORMS, USAGE } from './constants.mjs';
import { assertSafeOutputDirectory, resolveBinaryInput } from './paths.mjs';
import { validateSources } from './validate.mjs';

function validateOptions(platform, output) {
  if (!platform) {
    throw new Error(`--platform is required. ${USAGE}`);
  }
  if (platform !== 'root' && !Object.hasOwn(PLATFORMS, platform)) {
    throw new Error(
      `unknown platform "${platform}". Expected root or one of: ${Object.keys(PLATFORMS).join(', ')}`,
    );
  }
  if (!output) {
    throw new Error(`--output is required. ${USAGE}`);
  }
}

function addPlanFile(plan, source, destination, label, mode) {
  let stat;
  try {
    stat = fs.statSync(source);
  } catch (error) {
    if (error && error.code === 'ENOENT') {
      throw new Error(`${label} does not exist: ${source}`);
    }
    throw new Error(`cannot access ${label} ${source}: ${error.message}`);
  }
  if (!stat.isFile()) {
    throw new Error(`${label} is not a file: ${source}`);
  }
  const entry = { source, destination };
  if (mode !== undefined) {
    entry.mode = mode;
  }
  plan.push(entry);
}

function addLicensePlan(plan, repositoryRoot) {
  for (const name of LICENSE_FILES) {
    addPlanFile(plan, path.join(repositoryRoot, name), name, `license file ${name}`);
  }
}

function buildRootPlan(npmRoot, repositoryRoot) {
  const plan = [];
  addPlanFile(plan, path.join(npmRoot, 'package.json'), 'package.json', 'root package.json');
  addPlanFile(
    plan,
    path.join(npmRoot, 'bin', 'navop-server.js'),
    path.join('bin', 'navop-server.js'),
    'launcher',
    0o755,
  );
  addPlanFile(plan, path.join(npmRoot, 'README.md'), 'README.md', 'root README.md');
  addLicensePlan(plan, repositoryRoot);
  return plan;
}

function buildPlatformPlan({ platform, binaryPath, npmRoot, repositoryRoot }) {
  const definition = PLATFORMS[platform];
  const plan = [];
  addPlanFile(
    plan,
    path.join(npmRoot, 'platforms', platform, 'package.json'),
    'package.json',
    `platform package.json for ${platform}`,
  );
  addPlanFile(plan, binaryPath, path.join('bin', definition.binary), 'binary', 0o755);
  addLicensePlan(plan, repositoryRoot);
  return plan;
}

function applyPlan(outputPath, plan) {
  fs.rmSync(outputPath, { recursive: true, force: true });
  fs.mkdirSync(outputPath, { recursive: true });
  for (const entry of plan) {
    const destination = path.join(outputPath, entry.destination);
    fs.mkdirSync(path.dirname(destination), { recursive: true });
    fs.copyFileSync(entry.source, destination);
    if (entry.mode !== undefined) {
      fs.chmodSync(destination, entry.mode);
    }
  }
}

export function prepare({
  platform,
  binary,
  output,
  npmRoot = NPM_ROOT,
  repositoryRoot,
} = {}) {
  validateOptions(platform, output);
  const resolvedNpmRoot = path.resolve(npmRoot);
  const resolvedRepositoryRoot = path.resolve(
    repositoryRoot || path.resolve(resolvedNpmRoot, '../../..'),
  );
  const outputPath = path.resolve(output);
  assertSafeOutputDirectory(outputPath, resolvedNpmRoot);
  const { root, platformPackages } = validateSources(resolvedNpmRoot, resolvedRepositoryRoot);
  const binaryPath =
    platform === 'root' ? null : resolveBinaryInput(binary, outputPath, platform);
  const plan =
    platform === 'root'
      ? buildRootPlan(resolvedNpmRoot, resolvedRepositoryRoot)
      : buildPlatformPlan({
          platform,
          binaryPath,
          npmRoot: resolvedNpmRoot,
          repositoryRoot: resolvedRepositoryRoot,
        });
  applyPlan(outputPath, plan);
  return {
    platform,
    output: outputPath,
    version: root.version,
    platformPackage: platformPackages[platform],
  };
}
