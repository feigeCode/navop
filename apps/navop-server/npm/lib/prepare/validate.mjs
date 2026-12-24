import fs from 'node:fs';
import path from 'node:path';
import {
  EXPECTED_LICENSE,
  LICENSE_FILES,
  NPM_ROOT,
  PLATFORM_PACKAGE_PREFIX,
  PLATFORMS,
  REPOSITORY_DIRECTORY,
  REPOSITORY_URL,
  ROOT_PACKAGE_NAME,
} from './constants.mjs';

export function readJson(file) {
  let text;
  try {
    text = fs.readFileSync(file, 'utf8');
  } catch (error) {
    throw new Error(`cannot read ${file}: ${error.message}`);
  }
  try {
    return JSON.parse(text);
  } catch (error) {
    throw new Error(`cannot parse ${file}: ${error.message}`);
  }
}

function sameStringArray(actual, expected) {
  return (
    Array.isArray(actual) &&
    actual.length === expected.length &&
    actual.every((value, index) => value === expected[index])
  );
}

function hasFileEntry(files, name) {
  if (!Array.isArray(files)) {
    return false;
  }
  return files.some((entry) => entry === name || entry === `${name}/`);
}

function validateFilesField(pkg, label, errors) {
  const required = ['bin', ...LICENSE_FILES];
  const missing = required.filter((name) => !hasFileEntry(pkg.files, name));
  if (missing.length > 0) {
    errors.push(`${label} must include ${missing.map((name) => `"${name}"`).join(', ')} in files`);
  }
}

function validateRepository(pkg, directory, label, errors) {
  const repository = pkg.repository;
  if (
    repository?.type !== 'git' ||
    repository.url !== REPOSITORY_URL ||
    repository.directory !== directory
  ) {
    errors.push(
      `${label} repository must be ${REPOSITORY_URL} with directory ${directory}`,
    );
  }
}

function validateRootPackage(root, errors) {
  if (root.name !== ROOT_PACKAGE_NAME) {
    errors.push(`root package name must be "${ROOT_PACKAGE_NAME}" (found "${root.name}")`);
  }
  if (typeof root.version !== 'string' || root.version.length === 0) {
    errors.push('root package version must be a non-empty string');
  }
  if (root.license !== EXPECTED_LICENSE) {
    errors.push(`root package license must be "${EXPECTED_LICENSE}" (found "${root.license}")`);
  }
  if (!root.bin || root.bin['navop-server'] !== 'bin/navop-server.js') {
    errors.push('root package bin must expose "navop-server": "bin/navop-server.js"');
  }
  validateRepository(root, REPOSITORY_DIRECTORY, 'root package', errors);
  validateFilesField(root, 'root package', errors);
}

function validateOptionalDependencies(root, version, errors) {
  const optional = root.optionalDependencies;
  if (!optional || typeof optional !== 'object') {
    errors.push('root package.json must declare optionalDependencies');
    return;
  }
  const expected = Object.keys(PLATFORMS).map((platform) => `${PLATFORM_PACKAGE_PREFIX}${platform}`);
  for (const packageName of expected) {
    const declared = optional[packageName];
    if (declared === undefined) {
      errors.push(`root optionalDependencies is missing ${packageName}@${version}`);
    } else if (declared !== version) {
      errors.push(
        `root optionalDependencies["${packageName}"] is "${declared}" but must pin the exact version "${version}"`,
      );
    }
  }
  for (const packageName of Object.keys(optional)) {
    if (packageName.startsWith(PLATFORM_PACKAGE_PREFIX) && !expected.includes(packageName)) {
      errors.push(`root optionalDependencies contains unexpected package "${packageName}"`);
    }
  }
}

function validateStringArrayField(actual, expected, label, errors) {
  if (!sameStringArray(actual, [expected])) {
    errors.push(`${label} must be ["${expected}"] (found ${JSON.stringify(actual)})`);
  }
}

function validatePlatformPackage(platform, definition, pkg, version, errors) {
  const packageName = `${PLATFORM_PACKAGE_PREFIX}${platform}`;
  if (pkg.name !== packageName) {
    errors.push(
      `platform package at platforms/${platform} must be named "${packageName}" (found "${pkg.name}")`,
    );
  }
  if (pkg.version !== version) {
    errors.push(
      `version mismatch: platform package ${packageName} has version "${pkg.version}" ` +
        `but root package has version "${version}"`,
    );
  }
  if (pkg.license !== EXPECTED_LICENSE) {
    errors.push(`platform package ${packageName} license must be "${EXPECTED_LICENSE}" (found "${pkg.license}")`);
  }
  validateRepository(
    pkg,
    `${REPOSITORY_DIRECTORY}/platforms/${platform}`,
    `platform package ${packageName}`,
    errors,
  );
  validateStringArrayField(pkg.os, definition.os, `platform package ${packageName} os`, errors);
  validateStringArrayField(pkg.cpu, definition.cpu, `platform package ${packageName} cpu`, errors);
  validateFilesField(pkg, `platform package ${packageName}`, errors);
}

function validatePlatformPackages(npmRoot, version, errors) {
  const platformPackages = {};
  for (const [platform, definition] of Object.entries(PLATFORMS)) {
    const packagePath = path.join(npmRoot, 'platforms', platform, 'package.json');
    let pkg;
    try {
      pkg = readJson(packagePath);
    } catch (error) {
      errors.push(error.message);
      continue;
    }
    platformPackages[platform] = pkg;
    validatePlatformPackage(platform, definition, pkg, version, errors);
  }
  return platformPackages;
}

export function parseCargoPackageVersion(text) {
  const lines = text.split(/\r?\n/);
  let inPackage = false;
  for (const line of lines) {
    const trimmed = line.trim();
    if (trimmed.startsWith('[') && trimmed.endsWith(']')) {
      inPackage = trimmed === '[package]';
      continue;
    }
    if (!inPackage) {
      continue;
    }
    const match = /^version\s*=\s*["']([^"']+)["']/.exec(trimmed);
    if (match) {
      return match[1];
    }
  }
  return null;
}

function validateCargoVersion(repositoryRoot, version, errors) {
  const cargoPath = path.join(repositoryRoot, 'apps', 'navop-server', 'Cargo.toml');
  let text;
  try {
    text = fs.readFileSync(cargoPath, 'utf8');
  } catch (error) {
    errors.push(`cannot read ${cargoPath}: ${error.message}`);
    return;
  }
  const cargoVersion = parseCargoPackageVersion(text);
  if (!cargoVersion) {
    errors.push(`could not find [package] version in ${cargoPath}`);
  } else if (cargoVersion !== version) {
    errors.push(
      `version mismatch: Cargo package navop-server has version "${cargoVersion}" ` +
        `but npm root package has version "${version}"`,
    );
  }
}

function validateLicenseSources(repositoryRoot, errors) {
  for (const name of LICENSE_FILES) {
    const file = path.join(repositoryRoot, name);
    try {
      if (!fs.statSync(file).isFile()) {
        errors.push(`license source is not a file: ${file}`);
      }
    } catch (error) {
      const reason = error && error.code === 'ENOENT' ? 'does not exist' : error.message;
      errors.push(`license source ${file} ${reason}`);
    }
  }
}

export function validateSources(
  npmRoot = NPM_ROOT,
  repositoryRoot = path.resolve(npmRoot, '../../..'),
) {
  const resolvedRepositoryRoot = path.resolve(repositoryRoot);
  const errors = [];
  const root = readJson(path.join(npmRoot, 'package.json'));
  const version = root.version;
  validateRootPackage(root, errors);
  const platformPackages = validatePlatformPackages(npmRoot, version, errors);
  validateOptionalDependencies(root, version, errors);
  validateCargoVersion(resolvedRepositoryRoot, version, errors);
  validateLicenseSources(resolvedRepositoryRoot, errors);
  if (errors.length > 0) {
    throw new Error(`source validation failed:\n- ${errors.join('\n- ')}`);
  }
  return { root, platformPackages, repositoryRoot: resolvedRepositoryRoot };
}
