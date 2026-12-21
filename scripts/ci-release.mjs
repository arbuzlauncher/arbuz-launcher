// Release planning is read-only. PRs and ordinary manual runs produce checked
// artifacts; only release events (or explicit publish=true) can publish.
import { appendFileSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { readReleaseFiles, releaseVersion, rcIdentity } from './release-version.mjs';
import { parseTagObject } from './release-publish-identity.mjs';

// Match the numeric RC identity used by the launcher updater. Keep the actual
// tag spelling intact when rebuilding historical releases.
function rcLabels(version) {
  const match = /^(\d+\.\d+\.\d+-)([0-9A-Za-z.-]+)$/.exec(version);
  return match && [match[1], match[2].split('.')];
}


function rcSeries(version) {
  const rc = rcLabels(version);
  if (!rc) return null;
  const [base, labels] = rc;
  if (labels.at(-2) !== 'rc' || !/^\d+$/.test(labels.at(-1))) return null;
  return [base + labels.slice(0, -1).join('.') + '.', BigInt(labels.at(-1))];
}

function availableRc(version, seen) {
  const series = rcSeries(rcIdentity(version));
  if (!series) return '';
  const [prefix, start] = series;
  let next = start;
  for (const value of seen) {
    const other = rcSeries(value);
    if (other && other[0] === prefix && other[1] >= next) next = other[1] + 1n;
  }
  return prefix + next;
}

export function assertTagAvailable(version, tags, ownTag = null, requireCanonical = true) {
  const normalized = rcIdentity(version);
  const names = tags.map(name => ({ raw: name, normalized: rcIdentity(name.replace(/^v/, '')) }));
  const hint = availableRc(version, names.map(t => t.normalized));
  const collision = names.find(t => t.normalized === normalized && t.raw !== ownTag);
  if (collision) throw new Error(`Release version already exists as ${collision.raw}.${hint ? ' Next available RC: ' + hint + '.' : ''} Re-run the original tag to rebuild it.`);
  if (requireCanonical && normalized !== version)
    throw new Error(`New release candidates must use numeric identifiers, e.g. ${hint}. Existing tags are not renamed.`);
}

export function makeReleasePlan(env, current, tags = [], canResume = () => false) {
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
    chosen = releaseVersion((branchPush && current.prerelease ? [a, b, c] : bump === 'patch' ? [a, b, c + 1] : bump === 'minor' ? [a, b + 1, 0] : [a + 1, 0, 0]).join('.'));
  }
  // Published legacy tags can still be rebuilt by their original name. For
  // a *new* RC require a numeric SemVer identifier (rc.10 instead of rc10).
  const publishing = explicitPublish || tagPush || branchPush;
  if (publishing) {
    const tag = 'v' + chosen.version;
    const ownTag = tagPush ? env.GITHUB_REF_NAME : canResume(tag) ? tag : null;
    assertTagAvailable(chosen.version, tags, ownTag, explicitPublish);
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
  if (process.argv[2] === '--check-new-tag') {
    // The full build can take an hour. Recheck the live tag names immediately
    // before publication, not just the tag snapshot read at workflow start.
    const chosen = releaseVersion(process.argv[3] ?? '');
    const listing = execFileSync('git', ['ls-remote', '--tags', '--refs', 'origin'], { encoding: 'utf8' });
    const tags = listing.split(/\r?\n/).filter(Boolean).map(row => row.split('\t')[1].replace(/^refs\/tags\//, ''));
    assertTagAvailable(chosen.version, tags);
  } else {
    const tags = execFileSync('git', ['tag', '--list'], { encoding: 'utf8' }).split(/\r?\n/).filter(Boolean);
    const run = process.env.GITHUB_RUN_ID;
    const source = process.env.GITHUB_SHA;
    const plan = makeReleasePlan(process.env, readReleaseFiles(), tags, tag => {
      if (!(Number(process.env.GITHUB_RUN_ATTEMPT) > 1) || !tags.includes(tag)) return false;
      try {
        const previous = parseTagObject(execFileSync('git', ['cat-file', 'tag', 'refs/tags/' + tag],
          { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }), tag);
        return previous?.run === run && previous.source === source;
      } catch { return false; }
    });
    for (const [key, value] of Object.entries(plan)) {
      if (process.env.GITHUB_OUTPUT) appendFileSync(process.env.GITHUB_OUTPUT, `${key}=${value}\n`);
      console.log(`${key}=${value}`);
    }
  }
}
