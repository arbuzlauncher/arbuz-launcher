import { lazy, Suspense, useCallback, useEffect, useRef, useState, type ReactNode } from 'react';
import { useShallow } from 'zustand/react/shallow';
import { open } from '@tauri-apps/plugin-dialog';
import { api, type Instance, type InstancePatch, type Loader } from '../lib/api';
import { pi } from '../lib/art';
import { gb } from '../lib/format';
import {
  JAVA_MAJORS,
  JVM_PRESETS,
  LOADERS,
  LOADER_LABEL,
  WINDOW_PRESETS,
} from '../lib/labels';
import { BUILTIN_ICONS } from '../lib/builtin';
import { recommendedRamMb } from '../lib/perf';
import { useVersionCatalog, applyInstanceIcon, askConfirm, changeInstanceGameDir, deleteSavedInstance, curAccount, iconUrl, saveInstance, useArtTheme, useStore, type Sec } from '../store';
import { useT } from '../lib/i18n';
import { VERSION_GROUPS, releaseJavaMajor } from '../lib/versions';
import { Avatar, IUp, RamSlider, Seg, Toggle } from './Controls';
import { CustomVersionModal } from './CustomVersionModal';

const ContentTab = lazy(() => import('./ContentTab').then((module) => ({ default: module.ContentTab })));
const ConsoleTab = lazy(() => import('./ConsoleTab').then((module) => ({ default: module.ConsoleTab })));
const LogsTab = lazy(() => import('./LogsTab').then((module) => ({ default: module.LogsTab })));
const PackTab = lazy(() => import('./PackTab').then((module) => ({ default: module.PackTab })));
const ScannerTab = lazy(() => import('./ScannerTab').then((module) => ({ default: module.ScannerTab })));
const ScreenshotsTab = lazy(() => import('./ScreenshotsTab').then((module) => ({ default: module.ScreenshotsTab })));
const ServersTab = lazy(() => import('./ServersTab').then((module) => ({ default: module.ServersTab })));
const BenchTab = lazy(() => import('./BenchTab').then((module) => ({ default: module.BenchTab })));
const SyncTab = lazy(() => import('./SyncTab').then((module) => ({ default: module.SyncTab })));
const UpdatesTab = lazy(() => import('./UpdatesTab').then((module) => ({ default: module.UpdatesTab })));
const WorldsTab = lazy(() => import('./WorldsTab').then((module) => ({ default: module.WorldsTab })));

const SECS: [Sec, string][] = [
  ['g', 'Общие'],
  ['j', 'Java и память'],
  ['w', 'Окно и запуск'],
  ['c', 'Контент'],
  ['p', 'Сборка'],
  ['u', 'Обновления'],
  ['m', 'Миры'],
  ['srv', 'Серверы'],
  ['v', 'Консоль'],
  ['lg', 'Логи'],
  ['s', 'Скриншоты'],
  ['sc', 'Безопасность'],
  ['sy', 'Синхронизация'],
  ['bm', 'Бенчмарк'],
];

export function InstanceSettings({ inst }: { inst: Instance }) {
  const s = useStore(useShallow(s => ({
    config: s.config,
    dataRoot: s.dataRoot,
    gameDirBusy: s.gameDirBusy,
    iconBust: s.iconBust,
    instances: s.instances,
    sec: s.sec,
    set: s.set,
    systemRamMb: s.systemRamMb,
    toastMsg: s.toastMsg,
    versions: s.versions,
  })));
  const t = useT();
  useVersionCatalog(s.sec === 'g');
  const theme = useArtTheme();
  const acc = useStore(curAccount);
  const skin = useStore(s => acc ? s.skins[acc.id] : null);
  const idx = Math.max(0, s.instances.indexOf(inst));
  const maxRam = Math.max(2048, Math.floor(s.systemRamMb / 512) * 512);
  const upd = (patch: InstancePatch) => saveInstance(inst.id, patch);
  /** Мод, конфиги которого нужно показать на вкладке «Сборка». */
  const [cfgMod, setCfgMod] = useState<{ id: string; name: string } | null>(null);
  const openConfigs = useCallback((name: string) => {
    setCfgMod({ id: inst.id, name });
    useStore.getState().set({ sec: 'p' });
  }, [inst.id]);

  const [customOpen, setCustomOpen] = useState(false);
  const [countingMods, setCountingMods] = useState(false);
  const ramRequest = useRef(0);
  useEffect(() => {
    setCountingMods(false);
    return () => { ++ramRequest.current; };
  }, [inst.id, inst.gameDir, s.sec]);

  const suggestRam = async () => {
    const request = ++ramRequest.current;
    setCountingMods(true);
    try {
      const mods = await api.enabledModCount(inst.id);
      const current = useStore.getState();
      // Do not overwrite a newer manual RAM edit or modify a different profile.
      if (request !== ramRequest.current || current.view !== 'p' || current.sec !== 'j' ||
          current.sel !== inst.id || !current.instances.includes(inst)) return;
      const target = recommendedRamMb(mods, current.systemRamMb);
      upd({ ramMaxMb: target, ramMinMb: Math.min(inst.ramMinMb, Math.max(512, target / 4)) });
    } catch (e) {
      if (request === ramRequest.current) s.toastMsg(String(e));
    } finally {
      if (request === ramRequest.current) setCountingMods(false);
    }
  };

  const updNum = (field: 'width' | 'height', raw: string) => {
    const n = parseInt(raw, 10);
    if (Number.isNaN(n)) return;
    upd({ [field]: Math.max(1, n) } as Partial<Instance>);
  };

  // Key the options as well as the response. A render between a profile
  // switch and its effect must never expose the previous loader's list.
  const [loaderAttempt, setLoaderAttempt] = useState(0);
  const loaderKey = JSON.stringify([inst.id, inst.loader, inst.mcVersion, loaderAttempt]);
  const [available, setAvailable] = useState<({ key: string } & (
    { versions: string[]; error?: never } | { versions?: never; error: string }
  )) | null>(null);
  const currentChoices = available?.key === loaderKey ? available : null;
  const versions = currentChoices?.versions ?? null;
  useEffect(() => {
    if (inst.loader === 'vanilla') return;
    let alive = true;
    api.listLoaderVersions(inst.loader, inst.mcVersion)
      .then((list) => { if (alive) setAvailable({ key: loaderKey, versions: list }); })
      .catch((error) => { if (alive) setAvailable({ key: loaderKey, error: String(error) }); });
    return () => { alive = false; };
  }, [loaderKey, inst.loader, inst.mcVersion]);

  const pickIcon = async () => {
    try {
      const p = await open({
        multiple: false,
        directory: false,
        filters: [{ name: t('Иконка'), extensions: ['png', 'jpg', 'jpeg', 'ico'] }],
      });
      if (typeof p !== 'string') return;
      const next = await api.setInstanceIcon(inst.id, p);
      applyInstanceIcon(next);
      // A newer preset choice made while the picker was open wins.
      const current = useStore.getState().instances.find(i => i.id === next.id);
      if (current?.iconPreset === inst.iconPreset && current?.iconPreset) {
        saveInstance(next.id, { iconPreset: null });
      }
    } catch (e) {
      s.toastMsg(String(e));
    }
  };

  const clearIcon = async () => {
    try {
      applyInstanceIcon(await api.clearInstanceIcon(inst.id));
    } catch (e) {
      s.toastMsg(String(e));
    }
  };

  /** Путь к Java вручную: выбор файла вместо автопоиска. */
  const pickJava = async () => {
    try {
      const p = await open({ multiple: false, directory: false });
      if (typeof p !== 'string') return;
      saveInstance(inst.id, { javaPath: p });
    } catch (e) {
      s.toastMsg(String(e));
    }
  };

  /** Своя папка игры: существующий .minecraft или пустая папка. */
  const pickGameDir = async () => {
    try {
      if (await changeInstanceGameDir(inst.id, async () => {
        const p = await open({ multiple: false, directory: true });
        return typeof p === 'string' ? api.setGameDir(inst.id, p) : null;
      })) s.toastMsg(t('Папка игры изменена'));
    } catch (e) {
      s.toastMsg(String(e));
    }
  };

  const resetGameDir = async (freshLocal = false) => {
    try {
      if (await changeInstanceGameDir(inst.id, async () => {
        if (freshLocal && !await askConfirm({
          title: t('Начать с пустой папки профиля?'),
          text: t('Внешняя папка останется на месте. Прежняя локальная копия, если она есть, сохранится рядом с новой папкой minecraft.'),
          yes: t('Создать пустую'),
        })) return null;
        return api.setGameDir(inst.id, null, freshLocal);
      })) s.toastMsg(t('Папка игры снова в профиле'));
    } catch (e) {
      s.toastMsg(String(e));
    }
  };

  const remove = async () => {
    const ok = await askConfirm({
      title: t('Удалить профиль?'),
      text: t('Профиль «{name}» и его папка с модами, конфигами и мирами будут удалены безвозвратно.', { name: inst.name }),
      yes: t('Удалить'),
      danger: true,
    });
    if (!ok) return;
    try {
      await deleteSavedInstance(inst.id, true);
    } catch (e) {
      s.toastMsg(String(e));
    }
  };

  let body: ReactNode = null;

  // Текущая версия может отсутствовать в списке (например, пришла из сборки).
  const lvOpts =
    inst.loaderVersion && !versions?.includes(inst.loaderVersion)
      ? [inst.loaderVersion, ...(versions ?? [])]
      : versions ?? [];
  // The original 1.20.1 NeoForge Maven line prepends the Minecraft version to stable builds.
  const autoVersion = inst.loader === 'neoforge'
    ? versions?.find((v) => !v.includes('-') || (inst.mcVersion === '1.20.1' && /^1\.20\.1-47(?:\.\d+)+$/.test(v)))
    : versions?.[0];

  if (s.sec === 'g') {
    body = (
      <>
        <label className="l">{t('Название')}</label>
        <input type="text" value={inst.name} onChange={(e) => upd({ name: e.target.value })} />

        <label className="l">{t('Загрузчик')}</label>
        <Seg
          items={LOADERS.map((l) => [l, LOADER_LABEL[l]] as [Loader, string])}
          value={inst.loader}
          onPick={(l) => { if (l !== inst.loader) upd({ loader: l, loaderVersion: null }); }}
        />

        {inst.loader !== 'vanilla' && (
          <>
            <label className="l">{t('Версия загрузчика')}</label>
            <select
              value={inst.loaderVersion ?? ''}
              disabled={!versions}
              onChange={(e) => {
                const v = e.target.value;
                if (versions && (!v || versions.includes(v))) upd({ loaderVersion: v || null });
              }}
            >
              <option value="">
                {autoVersion
                  ? t('Автоматически ({v})', { v: autoVersion })
                  : t('Автоматически')}
              </option>
              {lvOpts.map((v) => (
                <option key={v} value={v}>
                  {v}
                </option>
              ))}
            </select>
            {!currentChoices && <p className="hint" role="status">{t('Загрузка версий…')}</p>}
            {currentChoices?.error !== undefined && (
              <div className="row g8" style={{ flexWrap: 'wrap' }}>
                <span role="alert">{t('Не удалось загрузить версии загрузчика.')} {currentChoices.error}</span>
                <button type="button" className="btn sm" onClick={() => setLoaderAttempt(n => n + 1)}>{t('Повторить')}</button>
              </div>
            )}
            {versions?.length === 0 && (
              <div className="row g8">
                <span className="hint">{t('Список версий пуст')}</span>
                <button type="button" className="btn sm" onClick={() => setLoaderAttempt(n => n + 1)}>{t('Повторить')}</button>
              </div>
            )}
          </>
        )}

        <label className="l">{t('Версия игры')}</label>
        <select
          value={inst.mcVersion}
          onChange={(e) => {
            const id = e.target.value;
            if (id === inst.mcVersion) return;
            const v = s.versions.find((x) => x.id === id);
            const javaMajor = inst.javaPath ? undefined : releaseJavaMajor(id, v?.kind);
            upd({ mcVersion: id, loaderVersion: null, ...(javaMajor === undefined ? {} : { javaMajor }) });
          }}
        >
          {!s.versions.some((v) => v.id === inst.mcVersion) && (
            <option value={inst.mcVersion}>{inst.mcVersion}</option>
          )}
          {VERSION_GROUPS.map(([kind, label]) => {
            const list = s.versions.filter((v) => v.kind === kind);
            if (list.length === 0) return null;
            return (
              <optgroup key={kind} label={t(label)}>
                {list.map((v) => (
                  <option key={v.id} value={v.id}>
                    {v.id}
                  </option>
                ))}
              </optgroup>
            );
          })}
        </select>

        <div className="row" style={{ marginTop: 6 }}>
          <button type="button" className="btn sm" onClick={() => setCustomOpen(true)}>{t('Своя версия')}</button>
        </div>
        {customOpen && <CustomVersionModal open versions={s.versions} onClose={() => setCustomOpen(false)} />}

        <label className="l">{t('Иконка профиля')}</label>
        <div className="row">
          {inst.icon || inst.iconPreset ? (
            pi({ biome: inst.biome, icon: iconUrl(s.dataRoot, inst.id, inst.icon, s.iconBust[inst.id]), preset: inst.iconPreset }, 64, idx, theme)
          ) : (
            <Avatar name={acc?.name ?? '?'} skin={skin} size={64} />
          )}
          <div>
            <button className="btn sm" onClick={() => void pickIcon()}>
              <IUp />
              {t('Загрузить файл')}
            </button>{' '}
            <button className="btn sm" onClick={() => void clearIcon()}>
              {t('Сбросить')}
            </button>
            <div className="hint" style={{ marginTop: 5 }}>
              .png, .jpg, .ico
            </div>
          </div>
        </div>

        <div className="presets">
          {BUILTIN_ICONS.map((ic) => (
            <button
              key={ic.id}
              type="button"
              className={'preset ic' + (inst.iconPreset === ic.id ? ' on' : '')}
              onClick={() => upd({ iconPreset: ic.id })}
              title={ic.id}
            >
              <img src={ic.url} alt="" />
            </button>
          ))}
        </div>

        {s.config.showPlaytimeStats && (
          <>
            <label className="l" style={{ marginTop: 18 }}>
              {t('Время игры')}
            </label>
            <div className="panel" style={{ padding: 14 }}>
              <b style={{ fontSize: 18, fontWeight: 600 }}>
                {t('{h} ч всего', {
                  h: (inst.playtimeSec / 3600).toFixed(1),
                })}
              </b>
              <div className="row" style={{ alignItems: 'flex-end', gap: 3, height: 44, marginTop: 10 }}>
                {(() => {
                  const days = Object.entries(inst.playtimeDays)
                    .map(([d, sec]) => ({ d, sec }))
                    .sort((a, b) => (a.d < b.d ? -1 : 1))
                    .slice(-28);
                  const max = Math.max(1, ...days.map((x) => x.sec));
                  return days.map((x) => (
                    <div
                      key={x.d}
                      title={`${x.d}: ${(x.sec / 3600).toFixed(1)} ч`}
                      style={{
                        flex: 1,
                        minWidth: 4,
                        height: `${Math.max(6, (x.sec / max) * 100)}%`,
                        background: 'var(--pri)',
                        borderRadius: 2,
                        opacity: 0.85,
                      }}
                    />
                  ));
                })()}
              </div>
              <div className="hint" style={{ marginTop: 6 }}>
                {t('Последние 28 дней игры')}
              </div>
            </div>
          </>
        )}

        <label className="l" style={{ marginTop: 18 }}>{t('Изолированная папка')}</label>
        <div className="panel" style={{ padding: 14 }}>
          <div className="hint" style={{ fontFamily: 'ui-monospace,monospace' }}>
            instances/{inst.id}/minecraft/
          </div>
          <div className="row g8" style={{ marginTop: 8, flexWrap: 'wrap' }}>
            {['mods', 'config', 'saves', 'resourcepacks', 'shaderpacks'].map((f) => (
              <span className="lab" key={f}>
                {f}/
              </span>
            ))}
          </div>
          <div className="hint" style={{ marginTop: 8 }}>
            {t('Моды, конфиги и миры не пересекаются с другими профилями')}
          </div>
        </div>

        <label className="l">{t('Папка игры')}</label>
        <div className="panel" style={{ padding: 14 }}>
          <div className="hint" style={{ fontFamily: 'ui-monospace,monospace', wordBreak: 'break-all' }}>
            {inst.gameDir || `instances/${inst.id}/minecraft/`}
          </div>
          <div className="row g8" style={{ marginTop: 8, flexWrap: 'wrap' }}>
            <button className="btn sm" disabled={s.gameDirBusy[inst.id]} onClick={() => void pickGameDir()}>
              {t('Выбрать папку')}
            </button>
            {inst.gameDir && (<>
              <button className="btn sm" disabled={s.gameDirBusy[inst.id]} onClick={() => void resetGameDir()}>
                {t('Вернуть папку профиля')}
              </button>
              <button className="btn sm" disabled={s.gameDirBusy[inst.id]} onClick={() => void resetGameDir(true)}>{t('Начать с пустой папки')}</button>
            </>)}
          </div>
          <div className="hint" style={{ marginTop: 8 }}>
            {t('Моды, миры, скриншоты и конфиги хранятся в этой папке. Подойдёт и существующий .minecraft — его содержимое останется на месте.')}
          </div>
        </div>

        <div style={{ marginTop: 18 }}>
          <button className="btn" onClick={() => void remove()}>
            {t('Удалить профиль')}
          </button>
        </div>
      </>
    );
  } else if (s.sec === 'j') {
    body = (
      <>
        <label className="l">{t('Оперативная память')}</label>
        <div className="panel" style={{ padding: 18 }}>
          <div className="row" style={{ justifyContent: 'space-between' }}>
            <span>{t('Минимум')}</span>
            <b>{gb(inst.ramMinMb)}</b>
          </div>
          <RamSlider
            value={inst.ramMinMb}
            min={512}
            max={maxRam}
            onChange={(v) => upd({ ramMinMb: v, ...(v > inst.ramMaxMb ? { ramMaxMb: v } : {}) })}
          />
          <div className="row" style={{ justifyContent: 'space-between', marginTop: 10 }}>
            <span>{t('Максимум')}</span>
            <b>{gb(inst.ramMaxMb)}</b>
          </div>
          <RamSlider
            value={inst.ramMaxMb}
            min={512}
            max={maxRam}
            onChange={(v) => upd({ ramMaxMb: v, ...(v < inst.ramMinMb ? { ramMinMb: v } : {}) })}
          />
          <div className="hint" style={{ marginTop: 4 }}>
            {t('В системе доступно {x}. Для сборок обычно хватает 4–8 ГБ.', { x: gb(s.systemRamMb) })}
          </div>
          {s.systemRamMb > 0 && inst.ramMaxMb + 1024 > s.systemRamMb && (
            <div className="hint" style={{ marginTop: 4, color: 'var(--err,#d9503f)' }}>
              {t('Столько ОЗУ система не отдаст: оставьте ей хотя бы 1 ГБ, иначе игра вылетит при запуске.')}
            </div>
          )}
          {inst.ramMaxMb < 2048 && (
            <div className="hint" style={{ marginTop: 4, color: '#e0a13f' }}>
              {t('Для сборок с модами меньше 2 ГБ почти всегда мало — начнутся лаги и вылеты.')}
            </div>
          )}
          <div className="row" style={{ justifyContent: 'flex-end', marginTop: 8 }}>
            <button className="btn sm" disabled={countingMods} onClick={() => void suggestRam()}>
              {t('Подобрать по модам')}
            </button>
          </div>
        </div>

        <div className="two">
          <div>
            <label className="l">{t('Версия Java')}</label>
            <Seg
              items={JAVA_MAJORS.map((j) => [String(j), String(j)] as [string, string])}
              value={String(inst.javaMajor)}
              onPick={(j) => upd({ javaMajor: Number(j) })}
            />
          </div>
          <div>
            <label className="l">{t('Путь к Java')}</label>
            <input
              type="text"
              placeholder={t('Автоопределение')}
              value={inst.javaPath ?? ''}
              onChange={(e) => upd({ javaPath: e.target.value || null })}
            />
            <div className="row g8" style={{ marginTop: 8 }}>
              <button className="btn sm" onClick={() => void pickJava()}>
                {t('Выбрать файл')}
              </button>
              {inst.javaPath && (
                <button className="btn sm" onClick={() => upd({ javaPath: null })}>
                  {t('Сбросить')}
                </button>
              )}
            </div>
            <div className="hint" style={{ marginTop: 6 }}>
              {t('Можно указать java/java.exe вручную — автопоиск тогда не используется.')}
            </div>
          </div>
        </div>

        <label className="l">{t('JVM-аргументы')}</label>
        <textarea
          value={inst.jvmArgs}
          placeholder="-Xss1M -XX:+UseG1GC"
          onChange={(e) => upd({ jvmArgs: e.target.value })}
        />
        <div className="row g8" style={{ marginTop: 8 }}>
          {JVM_PRESETS.map(([n, v]) => (
            <button key={n} className="btn sm" onClick={() => upd({ jvmArgs: v })}>
              {n}
            </button>
          ))}
        </div>
      </>
    );
  } else if (s.sec === 'w') {
    body = (
      <>
        <div className="sw">
          <div>
            <b style={{ fontWeight: 500 }}>{t('Полноэкранный режим')}</b>
            <div className="hint">{t('Запускать игру на весь экран')}</div>
          </div>
          <Toggle label={t('Полноэкранный режим')} on={inst.fullscreen} onClick={() => upd({ fullscreen: !inst.fullscreen })} />
        </div>
        <div className="two" style={inst.fullscreen ? { opacity: 0.4, pointerEvents: 'none' } : undefined}>
          <div>
            <label className="l">{t('Ширина')}</label>
            <input type="text" disabled={inst.fullscreen} aria-label={t('Ширина')} value={inst.width} onChange={(e) => updNum('width', e.target.value)} />
          </div>
          <div>
            <label className="l">{t('Высота')}</label>
            <input type="text" disabled={inst.fullscreen} aria-label={t('Высота')} value={inst.height} onChange={(e) => updNum('height', e.target.value)} />
          </div>
        </div>
        <div className="row g8" style={{ marginTop: 12 }}>
          {WINDOW_PRESETS.map(([w, h]) => (
            <button key={w} className="btn sm" onClick={() => upd({ width: w, height: h })}>
              {w}×{h}
            </button>
          ))}
        </div>
      </>
    );
  } else if (s.sec === 'c') {
    body = (
      <ContentTab
        key={JSON.stringify([inst.id, inst.gameDir])}
        inst={inst}
        onOpenConfigs={openConfigs}
      />
    );
  } else if (s.sec === 'p') {
    body = <PackTab key={JSON.stringify([inst.id, inst.gameDir])} inst={inst} initialMod={cfgMod?.id === inst.id ? cfgMod.name : null} />;
  } else if (s.sec === 'u') {
    body = <UpdatesTab key={inst.id} inst={inst} />;
  } else if (s.sec === 'm') {
    body = <WorldsTab inst={inst} />;
  } else if (s.sec === 'srv') {
    body = <ServersTab key={inst.id} inst={inst} />;
  } else if (s.sec === 'v') {
    body = <ConsoleTab key={JSON.stringify([inst.id, inst.gameDir])} inst={inst} />;
  } else if (s.sec === 'lg') {
    body = <LogsTab key={inst.id} inst={inst} />;
  } else if (s.sec === 'sc') {
    body = <ScannerTab inst={inst} />;

  } else if (s.sec === 'sy') {
    body = <SyncTab inst={inst} />;
  } else if (s.sec === 'bm') {
    body = <BenchTab key={inst.id} inst={inst} />;
  } else {
    body = <ScreenshotsTab key={JSON.stringify([inst.id, inst.gameDir])} inst={inst} />;
  }

  return (
    <div className="row" style={{ alignItems: 'flex-start', gap: 28 }}>
      <nav className="side panel" aria-label={t('Настройки профиля')}>
        {SECS.map(([key, label]) => (
          <button
            key={key}
            type="button"
            className={'sd' + (s.sec === key ? ' on' : '')}
            aria-current={s.sec === key ? 'true' : undefined}
            onClick={() => {
              // Вкладка «Сборка» из меню открывается без фильтра по моду.
              setCfgMod(null);
              s.set({ sec: key });
            }}
          >
            {t(label)}
          </button>
        ))}
      </nav>
      <div style={{ flex: 1, minWidth: 0, maxWidth: ['c', 'p', 'm', 'srv', 's', 'v', 'sc', 'sy', 'bm'].includes(s.sec) ? 'none' : 640 }}>
        <Suspense fallback={<p className="hint" role="status">{t('Загрузка…')}</p>}>{body}</Suspense>
      </div>
    </div>
  );
}
