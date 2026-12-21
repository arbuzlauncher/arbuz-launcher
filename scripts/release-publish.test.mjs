import test from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync, mkdirSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createHash } from 'node:crypto';
import { lookupRelease, planReleaseAssets, publishRef, verifiedFiles } from './release-publish.mjs';
import { expectedFiles } from './ci-promote.mjs';
import { makeReleasePlan } from './ci-release.mjs';
import { releaseVersion } from './release-version.mjs';

test('publication can resume the same stamped tag without rewriting it or another candidate', () => {
  const temp = mkdtempSync(join(tmpdir(), 'arb-publish-'));
  const invoke = (cwd, ...args) => execFileSync('git', args, { cwd, encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'pipe'], env: { ...process.env, GIT_CONFIG_GLOBAL: '/dev/null',
      GIT_CONFIG_NOSYSTEM: '1', GIT_AUTHOR_NAME: 'Fixture', GIT_AUTHOR_EMAIL: 'fixture@example.invalid',
      GIT_COMMITTER_NAME: 'Fixture', GIT_COMMITTER_EMAIL: 'fixture@example.invalid' } }).trimEnd();
  try {
    const remote = join(temp, 'remote.git'), first = join(temp, 'first'), retry = join(temp, 'retry');
    mkdirSync(first);
    invoke(temp, 'init', '--bare', remote);
    const get = (...args) => invoke(first, ...args);
    get('init', '-b', 'dev');
    get('remote', 'add', 'origin', remote);
    writeFileSync(join(first, 'version.txt'), 'source');
    get('add', 'version.txt');
    get('commit', '-m', 'fixture');
    get('push', 'origin', 'dev');
    const config = { source: get('rev-parse', 'HEAD'), run: '12345', manifest: 'a'.repeat(64),
      version: '1.0.12-dev.rc.2', tag: 'v1.0.12-dev.rc.2', branch: 'dev' };
    writeFileSync(join(first, 'version.txt'), config.version);
    get('add', 'version.txt');
    assert.equal(publishRef(get, config), 'created');
    const before = get('ls-remote', 'origin', 'refs/tags/' + config.tag, 'refs/heads/dev');
    const branch = get('rev-parse', 'HEAD');

    invoke(temp, 'clone', '--branch', 'dev', remote, retry);
    const again = (...args) => invoke(retry, ...args);
    again('checkout', '--detach', config.source);
    writeFileSync(join(retry, 'version.txt'), config.version);
    again('add', 'version.txt');
    assert.equal(publishRef(again, config), 'resumed');
    assert.equal(again('ls-remote', 'origin', 'refs/tags/' + config.tag, 'refs/heads/dev'), before);
    assert.notEqual(branch, config.source);
    assert.throws(() => publishRef(again, { ...config, run: '12346' }), /another publication/);
    assert.throws(() => publishRef(again, { ...config, manifest: 'b'.repeat(64) }), /different files/);
    writeFileSync(join(retry, 'version.txt'), 'wrong stamp');
    again('add', 'version.txt');
    assert.throws(() => publishRef(again, config), /different stamped source tree/);
  } finally { rmSync(temp, { recursive: true, force: true }); }
});

test('same-run planner exception permits only the recognized exact tag, never an RC alias', () => {
  const env = { GITHUB_EVENT_NAME: 'workflow_dispatch', GITHUB_SHA: 'b'.repeat(40),
    GITHUB_REF_TYPE: 'branch', GITHUB_REF_NAME: 'dev', PUBLISH: 'true' };
  const current = releaseVersion('1.0.12-dev.rc.2');
  const tag = 'v' + current.version;
  assert.throws(() => makeReleasePlan(env, current, [tag]), /already exists/);
  assert(makeReleasePlan(env, current, [tag], name => name === tag).publish);
  assert.throws(() => makeReleasePlan(env, current, [tag, 'v1.0.12-dev.rc2'], name => name === tag), /already exists/);
});

test('pre-existing tag publication uses the same verified asset plan and final check', () => {
  const version = '1.0.11-dev.rc.3';
  const tag = 'v' + version;
  const env = {
    GITHUB_EVENT_NAME: 'push', GITHUB_SHA: 'b'.repeat(40),
    GITHUB_REF_TYPE: 'tag', GITHUB_REF_NAME: tag, GITHUB_RUN_ATTEMPT: '2',
  };
  const plan = makeReleasePlan(env, releaseVersion(version), [tag]);
  assert.equal(plan.publish, true);
  assert.equal(plan.create_tag, false);
  const workflow = readFileSync(new URL('../.github/workflows/build.yml', import.meta.url), 'utf8');
  const steps = workflow.split(/^  release:\s*$/m)[1].split(/^      - /m).slice(1);
  const find = match => steps.find(chunk => chunk.includes(match));
  const checkout = find('uses: actions/checkout');
  const writeRef = find('release-publish.mjs publish-ref');
  const assets = find('release-publish.mjs missing-assets');
  const action = find('uses: softprops/action-gh-release');
  const verify = find('release-publish.mjs verify-published');
  assert.match(writeRef, /outputs\.create_tag == 'true'/);
  for (const step of [checkout, assets, action, verify]) assert.doesNotMatch(step, /outputs\.create_tag/);
  assert.equal(steps.filter(s => s.includes('uses: softprops/action-gh-release')).length, 1);
  assert.match(action, /overwrite_files: false/);
  assert.match(action, /files: \$\{\{ steps\.assets\.outputs\.missing \}\}/);
  assert(steps.indexOf(checkout) < steps.indexOf(assets));
  assert(steps.indexOf(assets) < steps.indexOf(action));
  assert(steps.indexOf(action) < steps.indexOf(verify));
});

test('asset retry never overwrites uploaded files or assumes a conflicting file is verified', () => {
  const local = { 'windows.exe': { size: 3, digest: 'sha256:' + 'a'.repeat(64) },
    'SHA256SUMS.txt': { size: 4, digest: 'sha256:' + 'b'.repeat(64) } };
  const version = '1.0.12-dev.rc.2';
  const data = (assets) => ({ tag_name: 'v' + version, draft: false, prerelease: true, assets });
  const a = { name: 'windows.exe', ...local['windows.exe'], state: 'uploaded' };
  const b = { name: 'SHA256SUMS.txt', ...local['SHA256SUMS.txt'], state: 'uploaded' };
  assert.deepEqual(planReleaseAssets(local, null, version), { publish: true, files: Object.keys(local) });
  assert.deepEqual(planReleaseAssets(local, data([a]), version), { publish: true, files: ['SHA256SUMS.txt'] });
  assert.deepEqual(planReleaseAssets(local, data([a,b]), version), { publish: false, files: [] });
  assert.deepEqual(planReleaseAssets(local, {...data([a]), draft: true}, version), { publish: true, files: [b.name] });
  assert.deepEqual(planReleaseAssets(local, {...data([a,b]), draft: true}, version), { publish: true, files: [] });
  for (const bad of [{ ...a, digest: null }, { ...a, size: 0, state: 'starter' },
    { ...a, digest: b.digest }, { ...a, name: 'unexpected.exe' }]) {
    assert.throws(() => planReleaseAssets(local, data([bad]), version), /differs/);
  }
  assert.throws(() => planReleaseAssets(local, data([a,a]), version), /differs/);
});

test('publication binds the complete local release file set to the checksum manifest', async () => {
  const temp = mkdtempSync(join(tmpdir(), 'arb-publish-assets-'));
  try {
    const version = '1.0.12-dev.rc.2';
    const names = expectedFiles(version).sort();
    const lines = names.map(name => {
      writeFileSync(join(temp, name), name);
      return createHash('sha256').update(name).digest('hex') + '  ./' + name;
    });
    writeFileSync(join(temp, 'SHA256SUMS.txt'), lines.join('\n') + '\n');
    const exact = await verifiedFiles(temp, version);
    assert.deepEqual(Object.keys(exact).sort(), [...names, 'SHA256SUMS.txt'].sort());
    writeFileSync(join(temp, names[0]), 'different bytes');
    await assert.rejects(verifiedFiles(temp, version), /checksums do not match/);
  } finally { rmSync(temp, { recursive: true, force: true }); }
});

test('finds a draft on the authenticated list when published-by-tag responds 404', async () => {
  const version = '1.0.12';
  const draft = { id: 21, tag_name: 'v' + version, draft: true, prerelease: false };
  const calls = [];
  const found = await lookupRelease(version, async (path, optional) => {
    calls.push(path);
    if (optional) return null;
    if (path.endsWith('page=1')) return { data: [{ id: 30, tag_name: 'v1.0.13' }], next: true };
    if (path.endsWith('page=2')) return { data: [draft], next: false };
    if (path === '/releases/21/assets?per_page=100') return { data: [], next: false };
    throw new Error('Unexpected request: ' + path);
  });
  assert.deepEqual(found, { ...draft, assets: [] });
  assert.equal(calls.length, 4);
  await assert.rejects(lookupRelease(version, async (_path, optional) =>
    optional ? null : { data: [draft, {...draft, id:22}], next:false }), /Multiple releases/);
});
