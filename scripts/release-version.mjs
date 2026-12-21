import { readFileSync } from 'node:fs';

// Release versions also become Windows resource versions. Do not silently
// truncate a component, and keep the SemVer suffix outside the PE resource.
export function releaseVersion(input) {
  const match = input.trim().replace(/^v/, '').match(
    /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$/
  );
  if (!match || match.slice(1, 4).some(value => Number(value) > 65535) ||
      match[4]?.split('.').some(value => /^0\d+$/.test(value))) {
    throw new Error(`Invalid release version: ${input}`);
  }
  return {
    version: match[0],
    windowsVersion: `${match.slice(1, 4).join('.')}.0`,
    prerelease: Boolean(match[4]),
    numbers: match.slice(1, 4).map(Number),
  };
}

export function readReleaseFiles() {
  const pkg = JSON.parse(readFileSync('package.json', 'utf8'));
  const conf = JSON.parse(readFileSync('src-tauri/tauri.conf.json', 'utf8'));
  const manifest = readFileSync('src-tauri/Cargo.toml', 'utf8');
  const lock = readFileSync('src-tauri/Cargo.lock', 'utf8');
  const manifestVersion = manifest.match(/^\[package\]\r?\n(?:(?!\[)[^\n]*\n)*?version\s*=\s*"([^"]+)"/m)?.[1];
  const lockVersion = lock.match(/^\[\[package\]\]\r?\nname = "arbuz-launcher"\r?\nversion = "([^"]+)"$/m)?.[1];
  const versions = [pkg.version, conf.version, manifestVersion, lockVersion];
  if (!versions.every(version => version === versions[0])) {
    throw new Error(`Version mismatch across package.json, tauri.conf.json, Cargo.toml, Cargo.lock: ${versions.join(', ')}`);
  }
  return releaseVersion(versions[0]);
}

// Used by release planning and native Debian metadata, never to rewrite tag URLs.
export function rcIdentity(version) {
  const match = /^(\d+\.\d+\.\d+-)([0-9A-Za-z.-]+)$/.exec(version);
  if (!match) return version;
  const base = match[1], labels = match[2].split('.');
  const legacy = /^rc(\d+)$/.exec(labels.at(-1));
  if (!legacy) return version;
  return base + [...labels.slice(0, -1), 'rc', String(BigInt(legacy[1]))].join('.');
}
