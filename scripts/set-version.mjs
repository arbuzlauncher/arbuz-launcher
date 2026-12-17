// One version for the package, native bundle, executable and Cargo lock.
import { readFileSync, writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname, join } from 'node:path';
import { releaseVersion } from './release-version.mjs';

const { version } = releaseVersion(process.argv[2] ?? '');
const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const files = [
  'package.json',
  'src-tauri/tauri.conf.json',
  'src-tauri/Cargo.toml',
  'src-tauri/Cargo.lock',
].map(path => join(root, path));
const [pkg, conf, manifest, lock] = files.map(file => readFileSync(file, 'utf8'));
const manifestPattern = /^(\[package\]\r?\n(?:(?!\[)[^\n]*\n)*?version\s*=\s*")[^"]+(")/m;
const lockPattern = /^(\[\[package\]\]\r?\nname = "arbuz-launcher"\r?\nversion = ")[^"]+(")/m;
if (!manifestPattern.test(manifest) || !lockPattern.test(lock)) {
  throw new Error('Arbuz package version is missing in Cargo.toml or Cargo.lock');
}
const newJson = raw => `${JSON.stringify({ ...JSON.parse(raw), version }, null, 2)}\n`;
const substitute = (_, prefix, suffix) => `${prefix}${version}${suffix}`;
const output = [
  newJson(pkg),
  newJson(conf),
  manifest.replace(manifestPattern, substitute),
  lock.replace(lockPattern, substitute),
];
for (const [index, file] of files.entries()) writeFileSync(file, output[index], 'utf8');
console.log(`version=${version}`);
