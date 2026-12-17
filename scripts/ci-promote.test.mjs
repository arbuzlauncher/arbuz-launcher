import assert from 'node:assert/strict';
import { mkdtempSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { expectedFiles, verifyFiles, verifySource } from './ci-promote.mjs';

const sha = 'a'.repeat(40);
const version = '1.0.11-dev.rc1';
const env = {
  GITHUB_EVENT_NAME: 'workflow_dispatch', GITHUB_REF: 'refs/heads/dev',
  GITHUB_SHA: sha, GITHUB_REPOSITORY: 'arbuzlauncher/arbuz-launcher', GITHUB_REPOSITORY_ID: '99',
  SOURCE_RUN_ID: '123', RELEASE_VERSION: version, PUBLISH: 'true', BUMP: 'none',
};
const base = '/repos/' + env.GITHUB_REPOSITORY;
const runPath = base + '/actions/runs/123';
const jobNames = [
  'Версия и тег', 'Проверка (tsc + cargo test)', 'Проверка интерфейса в Chromium',
  'Windows (exe + setup)', 'macOS (universal dmg)', 'Linux (AppImage, deb, rpm, tar.xz)',
];
function fixture() {
  const ref = { ref: 'refs/heads/dev', object: { sha } };
  const run = { id: 123, path: '.github/workflows/build.yml@dev', event: 'push', head_branch: 'dev',
    head_sha: sha, repository: { id: 99 }, head_repository: { id: 99 },
    status: 'completed', conclusion: 'success', run_attempt: 2 };
  const jobs = jobNames.map(name => ({ name, status: 'completed', conclusion: 'success', head_sha: sha, run_id: 123 }));
  const artifacts = ['windows', 'macos', 'linux'].map((platform, i) => ({
    name: 'Arbuz-Launcher-' + platform, id: i + 700, expired: false, size_in_bytes: 42, digest: 'sha256:' + 'b'.repeat(64),
    workflow_run: { id: 123, head_branch: 'dev', head_sha: sha, repository_id: 99, head_repository_id: 99 },
  }));
  const data = new Map([
    [runPath, run], [base + '/git/ref/heads/dev', ref],
    [runPath + '/jobs?filter=latest&per_page=100', { total_count: 6, jobs }],
    [runPath + '/artifacts?per_page=100', { total_count: 3, artifacts }],
  ]);
  const get = async key => {
    assert.ok(data.has(key), 'unexpected endpoint ' + key);
    return data.get(key);
  };
  return { ref, run, jobs, artifacts, get };
}

test('promote pins three immutable artifact IDs after all build gates succeed', async () => {
  assert.deepEqual(await verifySource(env, version, fixture().get), [700, 701, 702]);
});

test('publish mode, dev branch, unbumped version, and numeric run ID are mandatory', async () => {
  for (const [changes, error] of [
    [{ GITHUB_REF: 'refs/heads/main' }, /from dev/],
    [{ PUBLISH: 'false' }, /publish=true/],
    [{ BUMP: 'patch' }, /bump=none/],
    [{ RELEASE_VERSION: '1.0.10' }, /checked-in prerelease/],
    [{ RELEASE_VERSION: '1.0.11-dev.rc2' }, /checked-in prerelease/],
    [{ SOURCE_RUN_ID: '123/../456' }, /Invalid source run ID/],
  ]) await assert.rejects(verifySource({ ...env, ...changes }, version, fixture().get), error);
});

test('fails closed on wrong source, stale refs, skipped checks and damaged artifacts', async () => {
  for (const [mutate, error] of [
    [f => { f.run.event = 'pull_request'; }, /Build push/],
    [f => { f.run.path = '.github/workflows/other.yml'; }, /Build push/],
    [f => { f.run.head_repository.id = 42; }, /belong to this repository/],
    [f => { f.run.head_sha = 'd'.repeat(40); }, /different branch or commit/],
    [f => { f.run.conclusion = 'cancelled'; }, /Build has not passed/],
    [f => { f.ref.object.sha = 'b'.repeat(40); }, /dev changed/],
    [f => { f.jobs[1].conclusion = 'skipped'; }, /Required Build job did not pass/],
    [f => { f.artifacts.pop(); }, /artifact inventory/],
    [f => { f.artifacts[0].expired = true; }, /invalid, expired/],
    [f => { f.artifacts[1].digest = 'none'; }, /invalid, expired/],
    [f => { f.artifacts[2].workflow_run.id = 456; }, /invalid, expired/],
    [f => { f.artifacts[2].id = 700; }, /Duplicate artifact IDs/],
  ]) {
    const f = fixture();
    mutate(f);
    await assert.rejects(verifySource(env, version, f.get), error);
  }
});

test('exact seven release filenames', () => {
  assert.deepEqual(expectedFiles(version), [
    'windows-x64-setup-v2.exe', 'windows-x64-portable.zip', 'macos-universal.dmg',
    'linux-x86_64.AppImage', 'linux-amd64.deb', 'linux-x86_64.rpm', 'linux-x86_64.tar.xz',
  ].map(p => 'Arbuz-Launcher-' + version + '-' + p));
});

test('release files must be present, non-empty and regular; extra files are rejected', t => {
  const dir = mkdtempSync(join(tmpdir(), 'arbuz-promote-test-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const files = expectedFiles(version).map(name => join(dir, name));
  assert.throws(() => verifyFiles(dir, version), /Unexpected release file set/);
  for (const file of files) writeFileSync(file, 'fixture');
  assert.doesNotThrow(() => verifyFiles(dir, version));
  const extra = join(dir, 'unexpected.txt');
  writeFileSync(extra, 'extra');
  assert.throws(() => verifyFiles(dir, version), /Unexpected release file set/);
  rmSync(extra);
  writeFileSync(files[0], '');
  assert.throws(() => verifyFiles(dir, version), /Missing, empty or non-regular/);
  rmSync(files[0]);
  symlinkSync(files[1], files[0]);
  assert.throws(() => verifyFiles(dir, version), /Missing, empty or non-regular/);
});
