import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { appendFileSync, lstatSync, readFileSync, readdirSync } from 'node:fs';
import { resolve, join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { assertTagAvailable } from './ci-release.mjs';
import { expectedFiles } from './ci-promote.mjs';
import { releaseVersion } from './release-version.mjs';
import { parseTagObject, publishIdentity } from './release-publish-identity.mjs';

const requireThat = (ok, why) => { if (!ok) throw new Error(why); };
const git = (...args) => execFileSync('git', args, { encoding: 'utf8' }).trimEnd();
export function publishRef(gitCommand, { source, run, manifest, version, tag, branch }) {
  const identity = publishIdentity(source, run, manifest);
  requireThat(['main','master','dev'].includes(branch) && tag === 'v' + releaseVersion(version).version,
    'Invalid publication destination');
  requireThat(gitCommand('rev-parse', 'HEAD') === source, 'Build source checkout changed');
  const tree = gitCommand('write-tree');
  const sourceTree = gitCommand('rev-parse', source + '^{tree}');
  const refs = new Map(gitCommand('ls-remote', '--tags', '--refs', 'origin').split('\n').filter(Boolean)
    .map(row => { const [hash, name] = row.split('\t'); return [name.replace(/^refs\/tags\//, ''), hash]; }));
  const present = refs.get(tag);
  assertTagAvailable(version, [...refs.keys()], present ? tag : null);
  if (present) {
    // Don't recreate even our own tag: a retry must be bound to the exact
    // previously verified files, source commit, workflow run, and stamped tree.
    gitCommand('fetch', '--no-tags', 'origin', 'refs/tags/' + tag);
    requireThat(gitCommand('rev-parse', 'FETCH_HEAD^{tag}') === present, 'Tag changed during retry');
    const old = parseTagObject(gitCommand('cat-file', 'tag', present), tag);
    requireThat(old?.source === source && old.run === run && old.manifest === manifest,
      'Existing tag belongs to another publication or has different files; retry with the original verified artifacts');
    const parents = gitCommand('rev-list', '--parents', '-n', '1', old.target);
    const sourceMatches = tree === sourceTree ? old.target === source : parents === old.target + ' ' + source;
    requireThat(sourceMatches && gitCommand('rev-parse', old.target + '^{tree}') === tree,
      'Existing tag has a different stamped source tree');
    return 'resumed';
  }

  requireThat(gitCommand('ls-remote', '--heads', 'origin', 'refs/heads/' + branch)
    === source + '\trefs/heads/' + branch, 'Release branch advanced since the verified build');
  if (tree !== sourceTree) gitCommand('commit', '-m', 'chore(release): ' + tag);
  requireThat(gitCommand('rev-parse', 'HEAD^{tree}') === tree, 'Published commit does not match the stamped tree');
  gitCommand('tag', '-a', tag, '-m', identity);
  gitCommand('push', '--atomic', 'origin', 'HEAD:refs/heads/' + branch, 'refs/tags/' + tag + ':refs/tags/' + tag);
  return 'created';
}

async function hashFile(path) {
  const hash = createHash('sha256');
  for await (const bytes of createReadStream(path)) hash.update(bytes);
  return hash.digest('hex');
}
export async function verifiedFiles(dist, version) {
  const expected = [...expectedFiles(version), 'SHA256SUMS.txt'].sort();
  const actual = readdirSync(dist).sort();
  requireThat(JSON.stringify(expected) === JSON.stringify(actual), 'Unexpected release file set');
  const result = {};
  for (const name of expected) {
    const path = join(dist, name);
    const stat = lstatSync(path);
    requireThat(stat.isFile() && stat.size > 0, 'Non-file or empty release artifact: ' + name);
    result[name] = { size: stat.size, digest: 'sha256:' + await hashFile(path) };
  }
  const lines = readFileSync(join(dist, 'SHA256SUMS.txt'), 'utf8').trimEnd().split('\n');
  const sums = expected.filter(name => name !== 'SHA256SUMS.txt')
    .map(name => result[name].digest.slice(7) + '  ./' + name);
  requireThat(JSON.stringify(lines) === JSON.stringify(sums), 'Release checksums do not match the verified artifacts');
  return result;
}

// The by-tag endpoint serves published releases. A failed stable upload can
// also leave a draft. Authenticated listing lets the same run verify it without
// blindly uploading all files again.
export async function lookupRelease(version, get) {
  const tag = 'v' + releaseVersion(version).version;
  const published = await get('/releases/tags/' + encodeURIComponent(tag), true);
  let release = published?.data ?? null;
  if (!release) {
    for (let page = 1; page <= 100; page++) {
      const listing = await get('/releases?per_page=100&page=' + page);
      requireThat(Array.isArray(listing.data), 'Incomplete release inventory');
      for (const candidate of listing.data) {
        if (candidate.tag_name === tag) {
          requireThat(!release, 'Multiple releases use this tag; refusing to guess');
          release = candidate;
        }
      }
      if (!listing.next) break;
      requireThat(page < 100, 'Incomplete release inventory');
    }
  }
  if (!release) return null;
  requireThat(Number.isSafeInteger(release.id) && release.id > 0, 'Invalid release ID');
  const assets = await get('/releases/' + release.id + '/assets?per_page=100');
  requireThat(Array.isArray(assets.data) && !assets.next, 'Incomplete asset inventory');
  return { ...release, assets: assets.data };
}

export function planReleaseAssets(local, release, version) {
  if (!release) return { publish: true, files: Object.keys(local) };
  const plan = releaseVersion(version);
  requireThat(release.tag_name === 'v' + plan.version && typeof release.draft === 'boolean'
    && release.prerelease === plan.prerelease && Array.isArray(release.assets),
    'Unexpected existing release metadata');
  const uploaded = new Set();
  for (const asset of release.assets) {
    const expected = Object.hasOwn(local, asset.name) && local[asset.name];
    requireThat(expected && !uploaded.has(asset.name) && asset.state === 'uploaded'
      && asset.size === expected.size && asset.digest === expected.digest,
      'Existing release file is incomplete or differs: ' + asset.name);
    uploaded.add(asset.name);
  }
  const files = Object.keys(local).filter(name => !uploaded.has(name));
  return { publish: release.draft || files.length > 0, files };
}

async function main(env, [op, dir]) {
  const version = releaseVersion(env.ARBUZ_VERSION).version;
  const dist = resolve(dir);
  const files = await verifiedFiles(dist, version);
  if (op === 'publish-ref') {
    console.log(publishRef(git, { source: env.ARBUZ_SOURCE, run: env.GITHUB_RUN_ID,
      manifest: files['SHA256SUMS.txt'].digest.slice(7), version, tag: env.ARBUZ_TAG, branch: env.ARBUZ_BRANCH }));
  } else if (op === 'missing-assets' || op === 'verify-published') {
    requireThat(/^[\w.-]+\/[\w.-]+$/.test(env.GITHUB_REPOSITORY ?? '')
      && env.GH_TOKEN && env.GITHUB_API_URL && env.GITHUB_OUTPUT, 'Missing release API settings');
    const release = await lookupRelease(version, async (endpoint, allow404) => {
      const response = await fetch(env.GITHUB_API_URL + '/repos/' + env.GITHUB_REPOSITORY + endpoint, {
        headers: { Authorization: 'Bearer ' + env.GH_TOKEN, Accept: 'application/vnd.github+json',
          'X-GitHub-Api-Version': '2022-11-28' },
        redirect: 'error', signal: AbortSignal.timeout(30000),
      });
      if (allow404 && response.status === 404) return null;
      requireThat(response.ok, 'Could not verify existing release: HTTP ' + response.status);
      return { data: await response.json(), next: /rel="next"/.test(response.headers.get('link') ?? '') };
    });
    const wanted = planReleaseAssets(files, release, version);
    if (op === 'verify-published') {
      requireThat(!wanted.publish, 'Release is not published with the complete verified asset set');
      console.log('Verified the published release and all assets');
      return;
    }
    appendFileSync(env.GITHUB_OUTPUT, 'publish=' + wanted.publish + '\nmissing<<ARBUZ_ASSET_LIST\n' +
      wanted.files.map(name => 'dist/' + name).join('\n') + '\nARBUZ_ASSET_LIST\n');
    console.log('Missing assets: ' + wanted.files.length);
  } else throw new Error('Expected publish-ref or missing-assets');
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  await main(process.env, process.argv.slice(2));
}
