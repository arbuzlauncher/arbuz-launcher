// Группы версий Minecraft для селекторов (свои, релизы, снапшоты, старые).
export const VERSION_GROUPS: [string, string][] = [
  ['custom', 'Свои версии'],
  ['release', 'Релизы'],
  ['snapshot', 'Снапшоты'],
  ['old_beta', 'Старые беты'],
  ['old_alpha', 'Старые альфы'],
];

/** Match the baseline for known releases; custom/snapshot metadata is resolved at launch. */
export function releaseJavaMajor(version: string, kind?: string): number | undefined {
  if (kind === 'old_alpha' || kind === 'old_beta') return 8;
  const match = /^(\d+)\.(\d+)(?:\.(\d+))?$/.exec(version);
  if (!match) return undefined;
  const major = Number(match[1]);
  const minor = Number(match[2]);
  const patch = Number(match[3] ?? 0);
  if (major >= 25) return 25;
  if (major !== 1) return undefined;
  return minor > 20 || (minor === 20 && patch >= 5) ? 21 : minor >= 17 ? 17 : 8;
}
