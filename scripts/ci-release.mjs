// Release planning is read-only. PRs and ordinary manual runs produce checked
// artifacts; only release events (or explicit publish=true) can publish.
import { appendFileSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { readReleaseFiles, releaseVersion } from './release-version.mjs';

export function makeReleasePlan(env, current) {
  const event = env.GITHUB_EVENT_NAME;
  const ref = env.GITHUB_SHA;
  if (!/^[a-f0-9]{40}$/.test(ref ?? '')) throw new Error('GitHub checkout SHA is missing');
  const branch = ['main', 'master'].includes(env.GITHUB_REF_NAME) && env.GITHUB_REF_TYPE === 'branch';
  const dev = env.GITHUB_REF_TYPE === 'branch' && env.GITHUB_REF_NAME === 'dev';
  const skip = /\[skip release\]/i.test(env.COMMIT_MSG ?? '');
  const releaseCommit = /^chore\(release\):/.test(env.COMMIT_MSG ?? '');
  const tagPush = event === 'push' && env.GITHUB_REF_TYPE === 'tag' && !skip;
  const branchPush = event === 'push' && branch && !skip && !releaseCommit;
  const manual = event === 'workflow_dispatch';
  const explicitPublish = manual && env.PUBLISH === 'true';
  if (explicitPublish && !(branch || dev)) throw new Error('Publishing from a manual run requires main, master or dev');
  const input = manual ? (env.RELEASE_INPUT ?? '').trim() : '';
  const bump = manual ? (env.BUMP || 'none') : branchPush ? 'patch' : 'none';
  if (!['none', 'patch', 'minor', 'major'].includes(bump)) throw new Error('Unrecognized release bump');
  let chosen = tagPush ? releaseVersion(env.GITHUB_REF_NAME) : input ? releaseVersion(input) : current;
  if (!tagPush && !input && bump !== 'none') {
    const [a, b, c] = current.numbers;
    chosen = releaseVersion((bump === 'patch' ? [a, b, c + 1] : bump === 'minor' ? [a, b + 1, 0] : [a + 1, 0, 0]).join('.'));
  }
  if (explicitPublish && dev && !chosen.prerelease) throw new Error('The dev branch can only publish prereleases');
  return {
    version: chosen.version,
    tag: `v${chosen.version}`,
    prerelease: chosen.prerelease,
    ref,
    branch: branch || dev ? env.GITHUB_REF_NAME : '',
    publish: tagPush || branchPush || explicitPublish,
    create_tag: !tagPush && (branchPush || explicitPublish),
  };
}

if (process.argv[1]?.replaceAll('\\', '/').endsWith('/ci-release.mjs')) {
  const plan = makeReleasePlan(process.env, readReleaseFiles());
  if (plan.create_tag) {
    const refs = execFileSync('git', ['tag', '--list', plan.tag], { encoding: 'utf8' }).trim();
    if (refs) throw new Error(`Release tag ${plan.tag} already exists. Re-run its tag workflow instead.`);
  }
  for (const [key, value] of Object.entries(plan)) {
    if (process.env.GITHUB_OUTPUT) appendFileSync(process.env.GITHUB_OUTPUT, `${key}=${value}\n`);
    console.log(`${key}=${value}`);
  }
}
