import { appendFileSync, lstatSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { readReleaseFiles, releaseVersion } from './release-version.mjs';

const workflowPath = '.github/workflows/build.yml';
const requiredJobs = [
  'Версия и тег', 'Проверка (tsc + cargo test)', 'Проверка интерфейса в Chromium',
  'Windows (exe + setup)', 'macOS (universal dmg)', 'Linux (AppImage, deb, rpm, tar.xz)',
];
const platforms = ['windows', 'macos', 'linux'];
const idPattern = /^[1-9][0-9]{0,15}$/;
const shaPattern = /^[a-f0-9]{40}$/;
const digestPattern = /^sha256:[a-f0-9]{64}$/;
function ensure(condition, reason) {
  if (!condition) throw new Error(reason);
}

export async function verifySource(env, version, get) {
  const { SOURCE_RUN_ID: id, GITHUB_SHA: sha, GITHUB_REPOSITORY: repo, GITHUB_REPOSITORY_ID: repoId } = env;
  ensure(env.GITHUB_EVENT_NAME === 'workflow_dispatch' && env.GITHUB_REF === 'refs/heads/dev',
    'Promotion must be dispatched from dev');
  ensure(env.PUBLISH === 'true' && env.BUMP === 'none', 'Promotion requires publish=true and bump=none');
  ensure(idPattern.test(id ?? '') && Number.isSafeInteger(Number(id)), 'Invalid source run ID');
  ensure(shaPattern.test(sha ?? ''), 'Invalid release SHA');
  ensure(idPattern.test(repoId ?? ''), 'Invalid repository ID');
  ensure(/^[\w.-]+\/[\w.-]+$/.test(repo ?? ''), 'Invalid repository name');
  const release = releaseVersion(env.RELEASE_VERSION);
  ensure(release.prerelease && release.version === version, 'Promotion requires the checked-in prerelease version');

  const base = '/repos/' + repo;
  const runPath = base + '/actions/runs/' + id;
  const run = await get(runPath);
  ensure(String(run.id) === id && [workflowPath, workflowPath + '@dev', workflowPath + '@refs/heads/dev'].includes(run.path) && run.event === 'push', 'Expected a Build push run');
  ensure(String(run.repository?.id) === repoId && String(run.head_repository?.id) === repoId,
    'Run and commit must belong to this repository');
  ensure(run.head_branch === 'dev' && run.head_sha === sha, 'Build was for a different branch or commit');
  ensure(run.status === 'completed' && run.conclusion === 'success', 'Build has not passed');
  ensure(Number.isSafeInteger(run.run_attempt) && run.run_attempt > 0, 'Missing run attempt');

  const [ref, jobsResponse, artifactsResponse] = await Promise.all([
    get(base + '/git/ref/heads/dev'),
    get(runPath + '/jobs?filter=latest&per_page=100'),
    get(runPath + '/artifacts?per_page=100'),
  ]);
  ensure(ref.ref === 'refs/heads/dev' && ref.object?.sha === sha, 'dev changed since dispatch');
  const { jobs, total_count: jobCount } = jobsResponse;
  ensure(Array.isArray(jobs) && jobs.length === jobCount, 'Incomplete Build job list');
  for (const name of requiredJobs) {
    const matches = jobs.filter(j => j.name === name);
    ensure(matches.length === 1 && matches[0].head_sha === sha && String(matches[0].run_id) === id &&
      matches[0].status === 'completed' && matches[0].conclusion === 'success',
    'Required Build job did not pass: ' + name);
  }
  const { artifacts, total_count: artifactCount } = artifactsResponse;
  ensure(Array.isArray(artifacts) && artifacts.length === artifactCount &&
    artifactCount === platforms.length, 'Unexpected Build artifact inventory');
  const ids = platforms.map(platform => {
    const matches = artifacts.filter(a => a.name === 'Arbuz-Launcher-' + platform);
    ensure(matches.length === 1, 'Expected one artifact for ' + platform);
    const a = matches[0];
    const wr = a.workflow_run;
    ensure(Number.isSafeInteger(a.id) && a.id > 0 && a.expired === false &&
      Number.isSafeInteger(a.size_in_bytes) && a.size_in_bytes > 0 && digestPattern.test(a.digest ?? '') &&
      String(wr?.id) === id && String(wr?.repository_id) === repoId &&
      String(wr?.head_repository_id) === repoId && wr?.head_branch === 'dev' && wr?.head_sha === sha,
    'Artifact is invalid, expired or from a different build: ' + platform);
    return a.id;
  });
  ensure(new Set(ids).size === platforms.length, 'Duplicate artifact IDs');
  return ids;
}

export function expectedFiles(version) {
  const prefix = 'Arbuz-Launcher-' + releaseVersion(version).version + '-';
  return [
    'windows-x64-setup-v2.exe', 'windows-x64-portable.zip', 'macos-universal.dmg',
    'linux-x86_64.AppImage', 'linux-amd64.deb', 'linux-x86_64.rpm', 'linux-x86_64.tar.xz',
  ].map(p => prefix + p);
}

export function verifyFiles(dir, version) {
  const names = readdirSync(dir).sort();
  const expected = expectedFiles(version).sort();
  ensure(names.length === expected.length && names.every((f, index) => f === expected[index]),
    'Unexpected release file set; expected exactly ' + expected.join(', '));
  for (const name of names) {
    const stat = lstatSync(join(dir, name));
    ensure(stat.isFile() && stat.size > 0, 'Missing, empty or non-regular release file: ' + name);
  }
}

async function main(env, [command, dist]) {
  if (command === 'verify-run') {
    ensure(env.GH_TOKEN && env.GITHUB_API_URL && env.GITHUB_OUTPUT, 'Missing GitHub API credentials or output');
    const ids = await verifySource(env, readReleaseFiles().version, async endpoint => {
      const response = await fetch(env.GITHUB_API_URL + endpoint, {
        headers: {
          Authorization: 'Bearer ' + env.GH_TOKEN,
          Accept: 'application/vnd.github+json',
          'X-GitHub-Api-Version': '2022-11-28',
        },
        redirect: 'error',
        signal: AbortSignal.timeout(30000),
      });
      ensure(response.ok, 'GitHub API request failed: HTTP ' + response.status);
      return response.json();
    });
    appendFileSync(env.GITHUB_OUTPUT, 'artifact_ids=' + ids.join(',') + '\n');
    console.log('Verified source Build run ' + env.SOURCE_RUN_ID);
  } else if (command === 'verify-files' && dist) {
    verifyFiles(dist, env.RELEASE_VERSION);
    console.log('Verified all seven release files');
  } else {
    throw new Error('Usage: ci-promote.mjs verify-run | verify-files DIR');
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  await main(process.env, process.argv.slice(2));
}
