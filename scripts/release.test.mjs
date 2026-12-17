import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readReleaseFiles, releaseVersion } from './release-version.mjs';
import { makeReleasePlan } from './ci-release.mjs';

const current = readReleaseFiles();
const sha = 'a'.repeat(40);
const defaults = { GITHUB_SHA: sha, GITHUB_REF_TYPE: 'branch', GITHUB_REF_NAME: 'main' };

test('separate stable and prerelease versions from the numeric Windows resource', () => {
  assert.deepEqual(releaseVersion('v1.0.10-dev.rc1'), {
    version: '1.0.10-dev.rc1', windowsVersion: '1.0.10.0', prerelease: true, numbers: [1, 0, 10],
  });
  assert.equal(releaseVersion('1.2.3').windowsVersion, '1.2.3.0');
  for (const bad of ['1.0.1a', '1.0.1-01', '01.0.1', '65536.0.0', '1.0.1-', '1.2']) {
    assert.throws(() => releaseVersion(bad));
  }
});

test('pushed RC comes from the tag, not the package file', () => {
  const plan = makeReleasePlan({ ...defaults, GITHUB_EVENT_NAME: 'push', GITHUB_REF_TYPE: 'tag',
    GITHUB_REF_NAME: 'v1.0.10-dev.rc1' }, current);
  assert.equal(plan.ref, sha);
  assert.equal(plan.tag, 'v1.0.10-dev.rc1');
  assert.equal(plan.version, '1.0.10-dev.rc1');
  assert.equal(plan.prerelease, true);
  assert.equal(plan.publish, true);
  assert.equal(plan.create_tag, false);
});

test('PRs, skipped releases and manual preview never publish', () => {
  const preview = { ...defaults, GITHUB_EVENT_NAME: 'workflow_dispatch', RELEASE_INPUT: '1.2.3-dev.rc2' };
  const skipped = { ...defaults, GITHUB_EVENT_NAME: 'push', COMMIT_MSG: '[skip release] changes' };
  for (const scenario of [{ ...preview, PUBLISH: 'false' }, skipped, {
    ...defaults, GITHUB_EVENT_NAME: 'pull_request', PUBLISH: 'true',
  }]) {
    const plan = makeReleasePlan(scenario, current);
    assert.equal(plan.publish, false);
    assert.equal(plan.create_tag, false);
  }
  assert.equal(makeReleasePlan(preview, current).version, '1.2.3-dev.rc2');
});

test('new publish is explicitly branched, deferring mutations until after packaging', () => {
  const plan = makeReleasePlan({ ...defaults, GITHUB_EVENT_NAME: 'workflow_dispatch',
    PUBLISH: 'true', RELEASE_INPUT: '1.0.11-rc.1' }, current);
  assert.equal(plan.prerelease, true);
  assert.equal(plan.publish, true);
  assert.equal(plan.create_tag, true);
  assert.equal(plan.branch, 'main');
  assert.throws(() => makeReleasePlan({ ...defaults, GITHUB_REF_NAME: 'experiment',
    GITHUB_EVENT_NAME: 'workflow_dispatch', PUBLISH: 'true' }, current));
});

test('dev runs packaging without publication and allows only an explicit prerelease publish', () => {
  const dev = { ...defaults, GITHUB_REF_NAME: 'dev' };
  const branch = makeReleasePlan({ ...dev, GITHUB_EVENT_NAME: 'push' }, current);
  assert.equal(branch.publish, false);
  assert.equal(branch.create_tag, false);
  const manual = { ...dev, GITHUB_EVENT_NAME: 'workflow_dispatch', PUBLISH: 'true' };
  const rc = makeReleasePlan({ ...manual, RELEASE_INPUT: '1.0.10-dev.rc2' }, current);
  assert.equal(rc.branch, 'dev');
  assert.equal(rc.tag, 'v1.0.10-dev.rc2');
  assert.equal(rc.create_tag, true);
  assert.throws(() => makeReleasePlan({ ...manual, RELEASE_INPUT: '1.0.10' }, current));
});
