// Вкладка «Миры» профиля (vWorlds из макета)
import { memo, useMemo, type CSSProperties } from 'react';
import { art, artCols } from '../lib/art';
import type { Instance, World } from '../lib/api';
import { fmtRelative } from '../lib/format';
import { useT } from '../lib/i18n';
import { isRunning, startProfile } from '../lib/launch';
import { loadProfileContent, useArtTheme, useStore } from '../store';

/** Картинка мира: у level.dat нет биома, поэтому берём биом профиля. */
const WorldRow = memo(function WorldRow({
  inst,
  world,
  index,
}: {
  inst: Instance;
  world: World;
  index: number;
}) {
  const theme = useArtTheme();
  const t = useT();
  const running = useStore((state) => isRunning(state, inst.id));
  const svg = useMemo(
    () => art(inst.biome, index * 9 + (inst.created % 100000), 288, 180, 12, artCols(inst.biome, index, theme)),
    [inst.biome, inst.created, index, theme],
  );

  return (
    <div className="lr" style={{ alignItems: 'center', '--i': index } as CSSProperties}>
      <div
        style={{ width: 120, height: 75, borderRadius: 'var(--r)', overflow: 'hidden', flex: 'none' }}
        dangerouslySetInnerHTML={{ __html: svg }}
      />
      <div className="d">
        <b style={{ fontSize: 15, fontWeight: 600 }}>{world.name}</b>
        <div className="hint">
          {!world.metadataUnreadable && `${world.mode} · ${fmtRelative(Math.floor(world.lastPlayedMs / 1000)).toLowerCase()} · `}saves/{world.dir}
        </div>
      </div>
      {world.metadataUnreadable && <span className="hint">{t('Не удалось прочитать данные мира. Проверьте копию в папке saves.')}</span>}
      {world.recoveryRequired && <span className="hint">{t('Доступна резервная копия level.dat_old. Восстановите мир в Minecraft.')}</span>}
      <button className="btn sm" disabled={running || world.recoveryRequired || world.metadataUnreadable} onClick={() => void startProfile(inst.id, world.dir)}>
        {t('Играть')}
      </button>
    </div>
  );
});

export function WorldsTab({ inst }: { inst: Instance }) {
  const worlds = useStore((s) => s.worlds);
  const loading = useStore((s) => s.worldsLoading);
  const error = useStore((s) => s.worldsError);
  const t = useT();

  if (error !== null) return <div className="panel" role="alert">
    {t('Не удалось загрузить миры')}: {error}{' '}
    <button className="btn sm" onClick={() => void loadProfileContent(inst.id)}>{t('Повторить')}</button>
  </div>;
  if (loading) return <div className="hint" role="status">{t('Загружаю миры…')}</div>;

  if (worlds.length === 0) {
    return (
      <div className="panel">
        <div className="hint" style={{ padding: 40, textAlign: 'center' }}>
          {t('Миров пока нет. Создайте мир в игре — он появится здесь.')}
        </div>
      </div>
    );
  }

  return (
    <div className="panel">
      {worlds.map((w, k) => (
        <WorldRow key={w.dir} inst={inst} world={w} index={k} />
      ))}
    </div>
  );
}
