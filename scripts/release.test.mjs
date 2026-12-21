import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readReleaseFiles, releaseVersion } from './release-version.mjs';
import { assertTagAvailable, makeReleasePlan } from './ci-release.mjs';
import { readFileSync } from 'node:fs';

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
  assert.throws(() => makeReleasePlan({ ...manual, RELEASE_INPUT: '1.0.10-dev.rc2' }, current), /1\.0\.10-dev\.rc\.2/);
  const rc = makeReleasePlan({ ...manual, RELEASE_INPUT: '1.0.10-dev.rc.2' }, current);
  assert.equal(rc.branch, 'dev');
  assert.equal(rc.tag, 'v1.0.10-dev.rc.2');
  assert.equal(rc.create_tag, true);
  assert.throws(() => makeReleasePlan({ ...manual, RELEASE_INPUT: '1.0.10' }, current));
});

test('ordinary merge of an RC promotes its base, not the following patch', () => {
  const push = { ...defaults, GITHUB_EVENT_NAME: 'push', COMMIT_MSG: 'Merge dev into main' };
  const rc = releaseVersion('1.0.11-dev.rc2');
  assert.equal(makeReleasePlan(push, rc).version, '1.0.11');
  assert.equal(makeReleasePlan(push, releaseVersion('1.0.11')).version, '1.0.12');
  assert.equal(makeReleasePlan({ ...defaults, GITHUB_EVENT_NAME: 'workflow_dispatch', BUMP: 'patch' }, rc).version, '1.0.12');
});

import { linuxPackageVersions } from './linux-package-version.mjs';
test('DEB and RPM pre-release sort below stable with same base, while superseding legacy epoch 0', () => {
  const rc = linuxPackageVersions('1.0.11-dev.rc2');
  const stable = linuxPackageVersions('1.0.11');
  assert.equal(rc.deb, '1:1.0.11~dev.rc.2-1');
  assert.equal(stable.deb, '1:1.0.11-1');
  assert.equal(rc.rpmVersion, stable.rpmVersion);
  assert.equal(rc.rpmRelease, '0.dev.rc2');
  assert.equal(stable.rpmRelease, '1');
  assert.equal(stable.rpmEpoch, 1);
});


test('release plan refuses a second spelling of an existing release; hints skip occupied RCs', () => {
  const env = { ...defaults, GITHUB_REF_NAME: 'dev', GITHUB_EVENT_NAME: 'workflow_dispatch',
    PUBLISH: 'true', RELEASE_INPUT: '1.0.11-dev.rc.2' };
  const old = 'v1.0.11-dev.rc2';
  assert.throws(() => makeReleasePlan(env, current, [old]), /Next available RC: 1\.0\.11-dev\.rc\.3/);
  assert.throws(() => makeReleasePlan({ ...env, RELEASE_INPUT: '1.0.11-dev.rc2' }, current,
    [old, 'v1.0.11-dev.rc.3', 'v1.0.12-dev.rc90']), /Next available RC: 1\.0\.11-dev\.rc\.4/);
  const next = makeReleasePlan({ ...env, RELEASE_INPUT: '1.0.11-dev.rc.3' }, current, [old]);
  assert.ok(next.create_tag);
  assert.equal(next.tag, 'v1.0.11-dev.rc.3');
  assert.equal(releaseVersion(next.version).windowsVersion, '1.0.11.0');
  const pushed = { ...env, GITHUB_EVENT_NAME: 'push', GITHUB_REF_TYPE: 'tag', GITHUB_REF_NAME: old };
  assert.ok(makeReleasePlan(pushed, current, [old]).publish);
  assert.throws(() => makeReleasePlan({ ...pushed, GITHUB_REF_NAME: 'v1.0.11-dev.rc.2' }, current,
    [old, 'v1.0.11-dev.rc.2']), /already exists/);
});

// Executed by the runtime's Rust tests as well.
test('RC identity normalizes only an entire final prerelease identifier', () => {
  const cases = JSON.parse(readFileSync(new URL('./fixtures/release-rc-identity.json', import.meta.url), 'utf8'));
  for (const [left, right, same] of cases) {
    for (const [a, b] of [[left, right], [right, left]]) {
      const check = () => assertTagAvailable(a, ['v' + b], null, false);
      if (same) assert.throws(check, /already exists/);
      else assert.doesNotThrow(check);
    }
  }
  assert.doesNotThrow(() => assertTagAvailable('1.2.3-beta-rc2', ['v1.2.3-beta-rc.2']));
});
