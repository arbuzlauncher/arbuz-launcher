// The past Linux RC packages used the unmodified SemVer in native headers,
// and can sort after their own stable release. Keep epoch 1 on all future
// packages so a user of the old published RC can still update normally.
import { readFileSync, writeFileSync, mkdtempSync, rmSync, statSync, existsSync, chmodSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { execFileSync } from 'node:child_process';
import { pathToFileURL } from 'node:url';
import { releaseVersion, rcIdentity } from './release-version.mjs';

export function linuxPackageVersions(input) {
  const { version, numbers } = releaseVersion(input);
  const base = numbers.join('.');
  const suffix = version.slice(base.length + 1);
  const debSuffix = rcIdentity(version).slice(base.length + 1);
  return { deb: '1:' + base + (debSuffix ? '~' + debSuffix : '') + '-1',
    rpmEpoch: 1, rpmVersion: base, rpmRelease: suffix ? '0.' + suffix.replaceAll('-', '_') : '1' };
}

// APT cannot correct old headers already distributed. Only intervene if
// dpkg considers the transition an upgrade yet the underlying version goes
// backwards after removing the historical epoch/RC spelling differences.
function guardMixedRcUpgrade(dir, target) {
  const script = join(dir, 'DEBIAN', 'preinst');
  const existing = existsSync(script) ? readFileSync(script, 'utf8') : '#!/bin/sh\n';
  const head = existing.match(/^#!\s*\/(?:usr\/)?bin\/(?:ba|da)?sh(?:[ \t][^\n]*)?\r?\n/);
  if (!head) throw new Error('Unsupported existing preinst; cannot safely compose Debian RC guard');
  // target comes from releaseVersion (digits/letters, periods and hyphens).
  const guard = [
    '# Arbuz: compare release identities before accepting a cross-era upgrade.',
    'if [ "${1:-}" = upgrade ] && [ -n "${2:-}" ] && dpkg --compare-versions "$2" lt ' + "'" + target + "'; then",
    '  arbuz_old=$2',
    '  case "$arbuz_old" in 0:*|1:*) arbuz_old=${arbuz_old#*:} ;; esac',
    // Historical headers used either the raw public SemVer or Debian tilde.
    "  arbuz_old=$(printf '%s\\n' \"$arbuz_old\" | sed -E 's/^([0-9]+\\.[0-9]+\\.[0-9]+)-((dev\\.)?rc\\.?[0-9]+)(-[0-9]+)?$/\\1~\\2\\4/;s/([.~])rc([0-9]+)(-[0-9]+)?$/\\1rc.\\2\\3/') || exit 1",
    '  if dpkg --compare-versions "$arbuz_old" gt ' + "'" + target.slice(2) + "'; then",
    "    echo 'Arbuz: this candidate is older than the installed release. Choose a newer version.' >&2",
    '    exit 1',
    '  fi',
    '  unset arbuz_old',
    'fi',
  ].join('\n') + '\n';
  writeFileSync(script, head[0] + guard + existing.slice(head[0].length));
  chmodSync(script, 0o755);
}

export function rewriteDeb(source, dest, version) {
  if (!statSync(source).isFile()) throw new Error('DEB input missing');
  const target = linuxPackageVersions(version).deb;
  const dir = mkdtempSync(join(tmpdir(), 'arbuz-deb-'));
  try {
    execFileSync('dpkg-deb', ['-R', source, dir]);
    const control = join(dir, 'DEBIAN', 'control');
    const before = readFileSync(control, 'utf8');
    const fields = before.match(/^Version: [^\r\n]+$/gm) ?? [];
    if (fields.length !== 1) throw new Error('Missing or ambiguous Version in DEB');
    writeFileSync(control, before.replace(fields[0], 'Version: ' + target));
    guardMixedRcUpgrade(dir, target);
    execFileSync('dpkg-deb', ['--root-owner-group', '--build', dir, dest]);
    const actual = execFileSync('dpkg-deb', ['-f', dest, 'Version'], { encoding: 'utf8' }).trim();
    if (actual !== target) throw new Error('DEB version does not match release plan');
  } finally { rmSync(dir, { recursive: true, force: true }); }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [op, v, a, b] = process.argv.slice(2);
  const vars = linuxPackageVersions(v);
  if (op === 'rpm-config') {
    // Change only native package metadata in a separate bundle-only pass.
    // The Rust binary and GUI were already compiled with the FULL version.
    const cfg = JSON.parse(readFileSync(a, 'utf8'));
    cfg.version = vars.rpmVersion;
    cfg.bundle ??= {};
    cfg.bundle.linux ??= {};
    cfg.bundle.linux.rpm = { ...cfg.bundle.linux.rpm, epoch: vars.rpmEpoch, release: vars.rpmRelease };
    writeFileSync(b, JSON.stringify(cfg));
  } else if (op === 'rewrite-deb') {
    rewriteDeb(a, b, v);
  } else if (op === 'check-rpm') {
    const evr = execFileSync('rpm', ['-qp', '--qf', '%{EPOCH}:%{VERSION}-%{RELEASE}', a], { encoding: 'utf8' });
    if (evr !== `${vars.rpmEpoch}:${vars.rpmVersion}-${vars.rpmRelease}`) throw new Error('RPM metadata mismatch: ' + evr);
  } else { throw new Error('Unknown Linux packaging action'); }
}
