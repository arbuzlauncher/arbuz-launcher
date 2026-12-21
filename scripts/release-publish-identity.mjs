const requireThat = (ok, why) => { if (!ok) throw new Error(why); };
const sha = /^[a-f0-9]{40}$/;
const runId = /^[1-9]\d*$/;
const digest = /^[a-f0-9]{64}$/;
export function publishIdentity(source, run, manifest) {
  requireThat(sha.test(source) && runId.test(run) && digest.test(manifest), 'Missing publication identity');
  return ['Arbuz verified publication v1', 'source=' + source, 'run=' + run, 'checksums=' + manifest].join('\n');
}

export function parseTagObject(raw, tag) {
  const split = raw.indexOf('\n\n');
  if (split < 0) return null;
  const header = raw.slice(0, split).split('\n');
  if (!header.includes('type commit') || !header.includes('tag ' + tag)
      || !sha.test(header[0]?.slice(7) ?? '') || !header[0].startsWith('object ')) return null;
  const lines = raw.slice(split + 2).trimEnd().split('\n');
  if (lines.length !== 4 || lines[0] !== 'Arbuz verified publication v1') return null;
  const [,source,run,manifest] = lines;
  if (!source.startsWith('source=') || !sha.test(source.slice(7))
      || !run.startsWith('run=') || !runId.test(run.slice(4))
      || !manifest.startsWith('checksums=') || !digest.test(manifest.slice(10))) return null;
  return { target: header[0].slice(7), source: source.slice(7), run: run.slice(4), manifest: manifest.slice(10) };
}
