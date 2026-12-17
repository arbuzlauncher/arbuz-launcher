// Stamp the single version from the release plan on all runners. Never infer
// a separate version from that runner's checkout or GitHub ref.
import { appendFileSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { readReleaseFiles, releaseVersion } from './release-version.mjs';

const planned = releaseVersion(process.env.RELEASE_INPUT ?? '');
execFileSync(process.execPath, ['scripts/set-version.mjs', planned.version], { stdio: 'inherit' });
const actual = readReleaseFiles();
if (actual.version !== planned.version) throw new Error('Build version did not match the release plan');
if (process.env.GITHUB_OUTPUT) {
  appendFileSync(process.env.GITHUB_OUTPUT, `version=${actual.version}\nwindows_version=${actual.windowsVersion}\n`);
}
