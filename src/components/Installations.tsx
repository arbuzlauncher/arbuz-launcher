// Экран «Установки»: все профили лаунчера в виде карточек.
import { memo, startTransition, useEffect, useMemo, useRef, useState, type Dispatch, type ReactElement, type SetStateAction } from 'react';
import { useShallow } from 'zustand/react/shallow';
import { open } from '@tauri-apps/plugin-dialog';
import { pi, type ArtTheme } from '../lib/art';
import { api, type Instance, type ModrinthProfile } from '../lib/api';
import { fmtRelative, gb } from '../lib/format';
import { useDialogFocus } from '../lib/dialog-focus';
import { useT } from '../lib/i18n';
import { activeLaunchIds, playInstance } from '../lib/launch';
import { LOADER_LABEL } from '../lib/labels';
import { askConfirm, deleteSavedInstance, curAccount, iconUrl, publishImportedInstance, refreshInstances, useArtTheme, useStore } from '../store';
import { AiPackModal } from './AiPackModal';
import { Avatar } from './Controls';
import { ExportPackModal } from './ExportPackModal';
import { NewProfileModal } from './NewProfileModal';
import { LaunchStatus } from './LaunchStatus';

export function Installations() {
  const s = useStore(useShallow(s => ({
    aiBuilder: s.config.aiBuilder,
    hideEmpty: s.config.hideEmpty,
    dataRoot: s.dataRoot,
    iconBust: s.iconBust,
    instanceListError: s.instanceListError,
    instanceListStatus: s.instanceListStatus,
    instances: s.instances,
    live: s.live,
    sel: s.sel,
    stopping: s.stopping,
  })));
  const t = useT();
  const theme = useArtTheme();
  const acc = useStore(curAccount);
  const skin = useStore(s => acc ? s.skins[acc.id] : null);
  const avatar = useMemo(() => <Avatar name={acc?.name ?? '?'} skin={skin} size={48} />, [acc?.name, skin]);
  const running = useStore(useShallow(activeLaunchIds));
  const { hideEmpty, instances } = s;
  const [empty, setEmpty] = useState<{ list: Instance[]; ids: Set<string> }>();
  useEffect(() => {
    if (!hideEmpty) return;
    const ids = instances.filter(i => !i.playtimeSec).map(i => i.id);
    if (!ids.length) return;
    let active = true;
    void api.emptyContentProfiles(ids).then(result => {
      if (active) setEmpty({ list: instances, ids: new Set(result) });
    }).catch(() => { if (active) setEmpty(undefined); });
    return () => { active = false; };
  }, [hideEmpty, instances]);
  const hidden = hideEmpty && empty?.list === instances ? empty.ids : undefined;
  // Show the first screen before mounting hundreds of offscreen controls.
  // Keep the full list reachable via keyboard, scrolling and find-in-page.
  const [expanded, setExpanded] = useState(false);
  const defer = !expanded && instances.length > 48;
  useEffect(() => {
    if (defer) startTransition(() => setExpanded(true));
  }, [defer]);
  const [menuFor, setMenuFor] = useState<string | null>(null);
  const [newOpen, setNewOpen] = useState(false);
  const [aiOpen, setAiOpen] = useState(false);
  const [reviewRuntime, setReviewRuntime] = useState<ModrinthProfile | null>(null);
  const [mrOpen, setMrOpen] = useState(false);
  const [mrList, setMrList] = useState<ModrinthProfile[] | null>(null);
  const [mrBusy, setMrBusy] = useState(false);
  const [mrError, setMrError] = useState<string | null>(null);
  const [prismOpen, setPrismOpen] = useState(false);
  const [exportFor, setExportFor] = useState<Instance | null>(null);

  const mrDialog = useRef<HTMLDivElement>(null);
  const prismDialog = useRef<HTMLDivElement>(null);
  const mrRead = useRef(0);
  const importLock = useRef(false);
  const [importBusy, setImportBusy] = useState(false);
  const closeMR = () => { if (!importLock.current) { ++mrRead.current; setMrOpen(false); } };
  const closePrism = () => { if (!importLock.current) setPrismOpen(false); };
  useDialogFocus(mrDialog, mrOpen, closeMR);
  useDialogFocus(prismDialog, prismOpen, closePrism);
  const startImport = () => {
    if (importLock.current) return false;
    importLock.current = true;
    setImportBusy(true);
    return true;
  };
  // Always publish a committed import, but do not switch a user who has since
  // navigated or selected another profile. Capture context before the file chooser.
  const importPublisher = () => {
    const origin = useStore.getState();
    return (inst: Instance) => {
      const now = useStore.getState();
      publishImportedInstance(inst, now.view === 'installs' && now.hist === origin.hist &&
        now.hp === origin.hp && now.sel === origin.sel ? 'sel' : null);
    };
  };
  const endImport = () => { importLock.current = false; setImportBusy(false); };

  /** Готовая сборка файлом: CurseForge .zip, Modrinth .mrpack или архив MultiMC/Prism. */
  const importPackFile = async (kind: 'curseforge' | 'modrinth' | 'prism') => {
    const ext = kind === 'modrinth' ? 'mrpack' : 'zip';
    const filter =
      kind === 'curseforge'
        ? t('Сборка CurseForge')
        : kind === 'modrinth'
          ? t('Сборка Modrinth')
          : t('Архив MultiMC/Prism');
    if (!startImport()) return;
    const publish = importPublisher();
    let progress = false;
    try {
      const path = await open({ multiple: false, filters: [{ name: filter, extensions: [ext] }] });
      if (typeof path !== 'string') return;
      const file = path.split(/[\\/]/).pop() ?? t('Сборка');
      progress = true;
      useStore.getState().set({ packName: file, packPct: 0 });
      const inst = await api.importPack(path);
      publish(inst);
      useStore.getState().toastMsg(t('Сборка импортирована: {name}', { name: inst.name }));
      if (kind === 'modrinth') setMrOpen(false);
      if (kind === 'prism') setPrismOpen(false);
    } catch (e) {
      useStore.getState().toastMsg(String(e));
    } finally {
      if (progress) useStore.getState().set({ packPct: null });
      endImport();
    }
  };

  const loadModrinthProfiles = async () => {
    const request = ++mrRead.current;
    setMrError(null);
    setMrBusy(true);
    try {
      const list = await api.listModrinthProfiles();
      if (request === mrRead.current) setMrList(list);
    } catch (e) {
      if (request === mrRead.current) setMrError(String(e));
    } finally {
      if (request === mrRead.current) setMrBusy(false);
    }
  };
  const openModrinth = () => {
    setReviewRuntime(null);
    setMrList(null);
    setMrOpen(true);
    void loadModrinthProfiles();
  };

  const importModrinth = async (p: ModrinthProfile, confirmed = false) => {
    if (p.needsRuntime && !confirmed) { setReviewRuntime(p); return; }
    if (!startImport()) return;
    const publish = importPublisher();
    try {
      const inst = await api.importModrinthProfile(p.path, confirmed ? { mcVersion: p.mcVersion.trim(), loader: p.loader, loaderVersion: p.loaderVersion?.trim() } : undefined);
      const st = useStore.getState();
      publish(inst);
      st.toastMsg(t('Профиль импортирован: {name}', { name: inst.name }));
      setMrOpen(false);
    } catch (e) {
      useStore.getState().toastMsg(String(e));
    } finally {
      endImport();
    }
  };

  const importPrism = async () => {
    if (!startImport()) return;
    const publish = importPublisher();
    try {
      const p = await open({ directory: true, multiple: false });
      if (typeof p !== 'string') return;
      const inst = await api.importPrismInstance(p);
      const st = useStore.getState();
      publish(inst);
      st.toastMsg(t('Профиль импортирован: {name}', { name: inst.name }));
      setPrismOpen(false);
    } catch (e) {
      useStore.getState().toastMsg(String(e));
    } finally { endImport(); }
  };

  const cards = [];
  for (const [index, i] of instances.entries()) {
    if (!i.playtimeSec && hidden?.has(i.id)) continue;
    cards.push(
      <InstallationCard key={i.id} i={i} index={index} on={s.sel === i.id}
        run={running.has(i.id)} stopping={s.stopping[i.id]} live={s.live[i.id]}
        dataRoot={s.dataRoot} bust={s.iconBust[i.id]} avatar={avatar} theme={theme} t={t}
        menuOpen={menuFor === i.id} setMenuFor={setMenuFor} setExportFor={setExportFor} />,
    );
    if (defer && cards.length === 24) break;
  }
  return (
    <div className="screen">
      <div className="screen-head">
        <div>
          <div className="screen-title">{t('Установки')}</div>
          <div className="screen-sub">{t('Каждая установка живёт в своей папке со своими модами и мирами.')}</div>
        </div>
        <div className="row g8" style={{ flexWrap: 'wrap', justifyContent: 'flex-end' }}>
          <button className="btn" disabled={importBusy} onClick={() => void importPackFile('curseforge')}>
            {t('Импорт CurseForge')}
          </button>
          <button className="btn" disabled={importBusy} onClick={() => setPrismOpen(true)}>
            {t('Импорт MultiMC/Prism')}
          </button>
          <button className="btn" disabled={importBusy} onClick={openModrinth}>
            {t('Импорт Modrinth')}
          </button>
          {s.aiBuilder && (
            <button className="btn" onClick={() => setAiOpen(true)}>
              {t('ИИ-сборка')}
            </button>
          )}
          <button className="btn pr" onClick={() => setNewOpen(true)}>
            + {t('Новый профиль')}
          </button>
        </div>
      </div>

      {menuFor && <div className="menu-backdrop" onClick={() => setMenuFor(null)} />}

      {s.instanceListStatus === 'loading' && <p className="hint" role="status">{t('Загружаю установки…')}</p>}
      {s.instanceListStatus === 'error' && (
        <div className="row g8" style={{ flexWrap: 'wrap', marginBottom: 12 }}>
          <span role="alert">{t('Не удалось загрузить установки.')} {s.instanceListError}</span>
          <button type="button" className="btn sm" onClick={() => void refreshInstances().catch(() => {})}>{t('Повторить')}</button>
        </div>
      )}
      {s.instanceListStatus === 'ready' && !s.instances.length && <p className="hint">{t('Установок пока нет.')}</p>}

      <div className="inst-list" aria-busy={defer}>{cards}</div>

      {mrOpen && (
        <div
          className="ov"
          onClick={(e) => {
            if (e.target === e.currentTarget) closeMR();
          }}
        >
          <div className="mod" ref={mrDialog} role="dialog" aria-modal="true" tabIndex={-1} aria-labelledby="import-mr-title">
            <div className="r">
              <h2 id="import-mr-title">{t('Импорт Modrinth')}</h2>
              <p className="hint" style={{ marginBottom: 14 }}>
                {t('Моды, конфиги и миры профиля скопируются в новый профиль лаунчера.')}
              </p>

              {reviewRuntime && <div className="panel" style={{padding:12}}>
                <b>{reviewRuntime.name}</b>
                <p>{t('Не удалось подтвердить параметры по манифесту. Укажите версию игры и загрузчик.')}</p>
                <label>{t('Версия Minecraft')}<input value={reviewRuntime.mcVersion} onChange={(e)=>setReviewRuntime({...reviewRuntime,mcVersion:e.target.value})}/></label>
                <label>{t('Загрузчик')}<select aria-label={t('Загрузчик')} value={reviewRuntime.loader} onChange={(e)=>setReviewRuntime({...reviewRuntime,loader:e.target.value,loaderVersion:null})}>
                  {['vanilla','fabric','quilt','forge','neoforge'].map(x=><option key={x} value={x}>{x}</option>)}</select></label>
                {reviewRuntime.loader!=='vanilla' && <label>{t('Версия загрузчика')}<input value={reviewRuntime.loaderVersion??''} placeholder={t('Авто')} onChange={(e)=>setReviewRuntime({...reviewRuntime,loaderVersion:e.target.value})}/></label>}
                <button className="btn pr" disabled={mrBusy || importBusy || !reviewRuntime.mcVersion.trim()} onClick={()=>void importModrinth(reviewRuntime,true)}>{t('Подтвердить импорт')}</button>
                <button className="btn" disabled={mrBusy || importBusy} onClick={()=>setReviewRuntime(null)}>{t('Назад')}</button>
              </div>}
              {mrBusy && <div className="hint" role="status">{t('Ищу профили…')}</div>}
              {mrError && (
                <div className="row g8" style={{ flexWrap: 'wrap' }}>
                  <span role="alert">{t('Не удалось загрузить профили Modrinth App.')} {mrError}</span>
                  <button type="button" className="btn sm" disabled={importBusy || mrBusy} onClick={() => void loadModrinthProfiles()}>
                    {t('Повторить')}
                  </button>
                </div>
              )}
              {!mrBusy && !mrError && mrList?.length === 0 && (
                <div className="hint">{t('Профили Modrinth App не найдены.')}</div>
              )}
              {!reviewRuntime && mrList && mrList.length > 0 && (
                <div className="acc-pick" style={{ maxHeight: 360, overflow: 'auto' }}>
                  {mrList.map((p) => (
                    <button
                      key={p.path}
                      type="button"
                      className="acc-card"
                      disabled={mrBusy || importBusy}
                      onClick={() => void importModrinth(p)}
                    >
                      <span className="acc-tx">
                        <b>{p.name}</b>
                        <span className="hint">
                          {(LOADER_LABEL as Record<string, string>)[p.loader] ?? p.loader}{' '}
                          {p.mcVersion}
                          {p.loaderVersion ? ` · ${p.loaderVersion}` : ''}
                          {p.mods > 0 ? ` · ${t('модов: {n}', { n: p.mods })}` : ''}
                        </span>
                      </span>
                      <span className="acc-go">→</span>
                    </button>
                  ))}
                </div>
              )}

              <div className="row g8" style={{ justifyContent: 'flex-end', marginTop: 18 }}>
                <button className="btn" disabled={importBusy} onClick={() => void importPackFile('modrinth')}>
                  {t('Выбрать .mrpack')}
                </button>
                <button className="btn" onClick={closeMR} disabled={importBusy}>
                  {t('Закрыть')}
                </button>
              </div>
            </div>
          </div>
        </div>
      )}

      {exportFor && <ExportPackModal inst={exportFor} onClose={() => setExportFor(null)} />}

      {prismOpen && (
        <div
          className="ov"
          onClick={(e) => {
            if (e.target === e.currentTarget) closePrism();
          }}
        >
          <div className="mod" ref={prismDialog} role="dialog" aria-modal="true" tabIndex={-1} aria-labelledby="import-prism-title">
            <div className="r">
              <h2 id="import-prism-title">{t('Импорт MultiMC/Prism')}</h2>
              <p className="hint" style={{ marginBottom: 14 }}>
                {t('Выберите папку установленного профиля или архив .zip, который экспортировал лаунчер.')}
              </p>
              <div className="row g8" style={{ flexWrap: 'wrap' }}>
                <button
                  className="btn pr"
                  disabled={importBusy} onClick={() => void importPrism()}
                >
                  {t('Папка профиля')}
                </button>
                <button className="btn" disabled={importBusy} onClick={() => void importPackFile('prism')}>
                  {t('Архив .zip')}
                </button>
              </div>
              <div className="row g8" style={{ justifyContent: 'flex-end', marginTop: 18 }}>
                <button className="btn" disabled={importBusy} onClick={closePrism}>
                  {t('Закрыть')}
                </button>
              </div>
            </div>
          </div>
        </div>
      )}

      <NewProfileModal open={newOpen} onClose={() => setNewOpen(false)} />
      <AiPackModal open={aiOpen} onClose={() => setAiOpen(false)} />
    </div>
  );
}

// Only active progress bars need to subscribe to percentage changes.
function InstallationProgress({ id, stopping }: { id: string; stopping?: boolean }) {
  const pct = useStore(state => state.running[id]);
  return <LaunchStatus pct={pct} stopping={stopping} />;
}

interface CardProps {
  i: Instance;
  index: number;
  on: boolean;
  run: boolean;
  live?: boolean;
  stopping?: boolean;
  dataRoot: string;
  bust?: number;
  avatar: ReactElement;
  theme: ArtTheme;
  t: ReturnType<typeof useT>;
  menuOpen: boolean;
  setMenuFor: Dispatch<SetStateAction<string | null>>;
  setExportFor: (i: Instance) => void;
}

const InstallationCard = memo(function InstallationCard({
  i, index, on, run, live, stopping, dataRoot, bust, avatar, theme, t, menuOpen, setMenuFor, setExportFor,
}: CardProps) {
  const tone = i.icon || i.iconPreset
    ? pi({ biome: i.biome, icon: iconUrl(dataRoot, i.id, i.icon, bust), preset: i.iconPreset }, 48, index, theme)
    : avatar;
  const remove = async () => {
    setMenuFor(null);
    const ok = await askConfirm({
      title: t('Удалить профиль?'),
      text: t('Профиль «{name}» и его папка с модами, конфигами и мирами будут удалены безвозвратно.', { name: i.name }),
      yes: t('Удалить'),
      danger: true,
    });
    if (!ok) return;
    try {
      await deleteSavedInstance(i.id);
    } catch (e) {
      useStore.getState().toastMsg(String(e));
    }
  };

  return (
    <div className={'inst-card' + (on ? ' on' : '') + (menuOpen ? ' menu-open' : '')}>
      <button
        type="button"
        className="inst-main"
        onClick={() => useStore.getState().set({ view: 'p', sel: i.id, sec: 'g', menu: false })}
      >
        <span className="inst-tone">{tone}</span>
        <span className="inst-info">
          <span className="inst-name">
            {i.name}
            {on && <span className="sel">{t('Выбран')}</span>}
          </span>
          <span className="inst-tags">
            <span className="inst-tag">{LOADER_LABEL[i.loader]}</span>
            <span>{i.mcVersion}</span>
            <span>{gb(i.ramMaxMb)}</span>
            <span className="inst-path">instances/{i.id.slice(0, 8)}</span>
          </span>
        </span>
      </button>

      {run && (stopping || !live) ?
        <InstallationProgress id={i.id} stopping={stopping} /> :
        <span className="inst-last">{fmtRelative(i.lastPlayed)}</span>}
      <div className="inst-actions">
        <button
          type="button"
          className="inst-tone"
          style={{ width: 38, height: 38, borderRadius: 5, cursor: 'pointer', border: 0 }}
          title={t('Открыть папку')}
          onClick={() => void api.openInstanceFolder(i.id).catch((e) => useStore.getState().toastMsg(String(e)))}
        >
          <svg viewBox="0 0 24 24" width="17" height="17" style={{ width: 17, height: 17 }} aria-hidden="true">
            <path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7z" fill="none" stroke="currentColor" strokeWidth="2" />
          </svg>
        </button>
        <button
          type="button"
          className="btn pr"
          style={{ height: 38, padding: '0 16px' }}
          disabled={stopping}
          onClick={() => void playInstance(i.id, null)}
        >
          {run ? t('Стоп') : t('Играть')}
        </button>
        <div
          onBlur={e => {
            if (!e.currentTarget.contains(e.relatedTarget)) setMenuFor(id => id === i.id ? null : id);
          }}
          onKeyDown={e => {
            if (e.key !== 'Escape' || !menuOpen) return;
            e.stopPropagation();
            e.preventDefault();
            e.currentTarget.querySelector('button')?.focus();
            setMenuFor(null);
          }}
        >
          <button
            type="button"
            id={'inst-more-' + i.id} className={'btn inst-more' + (menuOpen ? ' on' : '')}
            title={t('Ещё')}
            aria-expanded={menuOpen}
            aria-controls={menuOpen ? 'inst-menu-' + i.id : undefined}
            onClick={(e) => {
              e.stopPropagation();
              setMenuFor(menuOpen ? null : i.id);
            }}
          >
            <svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true">
              <circle cx="12" cy="5" r="1.7" />
              <circle cx="12" cy="12" r="1.7" />
              <circle cx="12" cy="19" r="1.7" />
            </svg>
          </button>
          {menuOpen && (
            <div className="inst-menu" id={'inst-menu-' + i.id}>
              <button
                type="button"
                onClick={() => {
                  setMenuFor(null);
                  useStore.getState().set({ view: 'p', sel: i.id, sec: 'g', menu: false });
                }}
              >
                {t('Настройки')}
              </button>
              <button
                type="button"
                onClick={() => {
                  setMenuFor(null);
                  void api.openInstanceFolder(i.id).catch((e) => useStore.getState().toastMsg(String(e)));
                }}
              >
                {t('Открыть папку')}
              </button>
              <button
                type="button"
                onClick={() => {
                  setMenuFor(null);
                  setExportFor(i);
                }}
              >
                {t('Экспорт…')}
              </button>
              <button type="button" className="danger" onClick={() => void remove()}>
                {t('Удалить')}
              </button>
            </div>
          )}
        </div>
      </div>
    </div>
  );
});
