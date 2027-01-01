// Вкладка «Синхронизация»: общие настройки между профилями.
//
// Пользователь выбирает главный профиль и ключи options.txt (или пресеты
// «управление/звук/графика»), опционально servers.dat. При запуске любого
// другого профиля лаунчер подмешивает только выбранные ключи, которые
// целевая версия игры знает.
import { useEffect, useMemo, useState } from 'react';
import { api, type Instance, type SyncSettings } from '../lib/api';
import { useT } from '../lib/i18n';
import { useStore } from '../store';
import { Toggle } from './Controls';

/** Пресеты: какие ключи включают (совпадает с sync::PRESETS). */
const PRESETS: [string, string, string[]][] = [
  ['control', 'Управление', ['key_']],
  ['sound', 'Звук', ['soundCategory_']],
  [
    'graphics',
    'Графика',
    [
      'fov', 'gamma', 'renderDistance', 'graphicsMode', 'maxFps', 'particles',
      'mipmapLevels', 'biomeBlendRadius', 'entityShadows', 'smoothLighting',
      'entityDistanceScaling', 'guiScale',
    ],
  ],
];

const EMPTY: SyncSettings = { master: '', keys: [], serversDat: false };

export function SyncTab({ inst }: { inst: Instance }) {
  const instances = useStore(s => s.instances);
  const t = useT();
  const sync = useStore(s => s.config.sync) ?? EMPTY;
  const masterAvailable = sync.master !== '' && instances.some(i => i.id === sync.master);
  const unavailable = sync.master !== '' && !masterAvailable;
  const [loaded, setOptions] = useState<{master:string; keys: Record<string,string>} | {master:string; error:string} | null>(null);
  const [attempt, retry] = useState(0);
  const result = loaded?.master === sync.master ? loaded : null;
  const options = result && 'keys' in result ? result.keys : null;
  const [filter, setFilter] = useState('');

  const setSync = (patch: Partial<SyncSettings>) => {
    const current = useStore.getState();
    current.setConfig({ ...current.config, sync: { ...(current.config.sync ?? EMPTY), ...patch } });
  };

  // Ключи главного профиля подгружаем при смене мастера.
  useEffect(() => {
    if (!masterAvailable) {
      setOptions(null);
      return;
    }
    let alive = true;
    setOptions(null);
    void api
      .syncMasterOptions(sync.master)
      .then((o) => {
        if (alive) setOptions({master:sync.master, keys:o});
      })
      .catch((e) => { if (alive) setOptions({master:sync.master,error:String(e)}); });
    return () => {
      alive = false;
    };
  }, [sync.master, masterAvailable, attempt]);

  const keys = useMemo(() => Object.keys(options ?? {}).sort(), [options]);
  const shown = useMemo(() => {
    const f = filter.trim().toLowerCase();
    if (!f) return keys;
    return keys.filter((k) => k.toLowerCase().includes(f));
  }, [keys, filter]);

  const applyPreset = (pats: string[]) => {
    const picked = new Set(sync.keys);
    for (const k of keys) {
      if (pats.some((p) => k === p || k.startsWith(p))) picked.add(k);
    }
    setSync({ keys: [...picked] });
  };

  const toggleKey = (k: string) => {
    const has = sync.keys.includes(k);
    setSync({ keys: has ? sync.keys.filter((x) => x !== k) : [...sync.keys, k] });
  };

  return (
    <div style={{ maxWidth: 720 }}>
      <label className="l" htmlFor="sync-master">{t('Главный профиль')}</label>
      <select id="sync-master"
        value={sync.master}
        onChange={(e) => setSync({ master: e.target.value, keys: [],
          ...(unavailable || !e.target.value ? { serversDat: false } : {}) })}
      >
        <option value="">{t('Не выбран')}</option>
        {unavailable && <option value={sync.master} disabled>{t('Главный профиль недоступен')}</option>}
        {instances.map((i) => (
          <option key={i.id} value={i.id}>
            {i.name}
          </option>
        ))}
      </select>
      {unavailable ? <p role="status">{t('Главный профиль недоступен. Выберите другой профиль или отключите синхронизацию.')}</p> : (
        <div className="hint" style={{ marginTop: 6 }}>
          {masterAvailable
            ? t('Настройки берутся из главного профиля и подмешиваются в остальные перед запуском. Этот профиль: {name}.', {
                name: sync.master === inst.id ? t('главный') : t('получатель'),
              })
            : t('Синхронизация выключена: главный профиль не выбран.')}
        </div>
      )}

      <div className="sw" style={{ marginTop: 14 }}>
        <div>
          <b style={{ fontWeight: 500 }}>{t('Список серверов (servers.dat)')}</b>
          <div className="hint">{t('Переносить список серверов главного профиля; исходный файл сохраняется один раз как servers.dat.bak-sync')}</div>
        </div>
        <Toggle label={t('Список серверов (servers.dat)')} on={masterAvailable && sync.serversDat} disabled={!masterAvailable} onClick={() => setSync({ serversDat: !sync.serversDat })} />
      </div>

      {masterAvailable && (
        <>
          <label className="l" style={{ marginTop: 18 }}>
            {t('Общие ключи options.txt')}
          </label>
          {result && 'error' in result ? (
            <div className="panel" role="alert">
              {t('Не удалось прочитать options.txt')}: {result.error}{' '}
              <button className="btn sm" onClick={() => retry(n => n + 1)}>{t('Повторить')}</button>
            </div>
          ) : !options ? (
            <div className="hint">{t('Загрузка…')}</div>
          ) : keys.length === 0 ? (
            <div className="hint">
              {t('В главном профиле пока нет ключей options.txt для синхронизации.')}
            </div>
          ) : (
            <>
              <div className="row g8" style={{ flexWrap: 'wrap', marginBottom: 8 }}>
                {PRESETS.map(([, label, pats]) => (
                  <button key={label} className="btn sm" onClick={() => applyPreset(pats)}>
                    {t(label)}
                  </button>
                ))}
                <button className="btn sm" onClick={() => setSync({ keys: [] })}>
                  {t('Сбросить')}
                </button>
                <span className="lab">{t('выбрано: {n}', { n: sync.keys.length })}</span>
              </div>
              <input
                type="text"
                placeholder={t('Поиск ключа…')}
                value={filter}
                onChange={(e) => setFilter(e.target.value)}
                style={{ marginBottom: 8 }}
              />
              <div className="panel" style={{ padding: '6px 12px', maxHeight: 340, overflowY: 'auto' }}>
                {shown.map((k) => (
                  <label
                    key={k}
                    className="row"
                    style={{ justifyContent: 'space-between', alignItems: 'center', padding: '5px 0', cursor: 'pointer' }}
                  >
                    <div style={{ minWidth: 0 }}>
                      <div style={{ fontFamily: 'ui-monospace,monospace', fontSize: 12.5 }}>{k}</div>
                      <div className="hint" style={{ fontFamily: 'ui-monospace,monospace' }}>
                        {(options[k] ?? '').slice(0, 60) || '—'}
                      </div>
                    </div>
                    <input type="checkbox" aria-label={k} checked={sync.keys.includes(k)} onChange={() => toggleKey(k)}
                      style={{ width: 16, height: 16, flex: 'none', accentColor: 'var(--pri)', cursor: 'pointer' }} />
                  </label>
                ))}
              </div>
              <div className="hint" style={{ marginTop: 8 }}>
                {t('Подмешиваются только ключи, которые есть в options.txt запускаемого профиля: неизвестные версии игры ключи пропускаются.')}
              </div>
            </>
          )}
        </>
      )}
    </div>
  );
}
