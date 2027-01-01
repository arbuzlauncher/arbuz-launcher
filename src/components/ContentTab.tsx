// Вкладка «Контент» профиля (vMods + cl из макета)
import { convertFileSrc } from '@tauri-apps/api/core';
import { memo, useCallback, useLayoutEffect, useMemo, useRef, useState, type CSSProperties } from 'react';
import { pi } from '../lib/art';
import { api, type ContentItem, type Instance } from '../lib/api';
import { fmtBytes } from '../lib/format';
import { useProjectIcon } from '../lib/project-icons';
import { useT } from '../lib/i18n';
import { LOADER_LABEL } from '../lib/labels';
import { curAccount, curInstance, askConfirm, answerConfirm, type ConfirmReq, iconUrl, loadProfileContent, useArtTheme, useStore } from '../store';
import { Avatar, Toggle } from './Controls';
import { ConflictsPanel } from './ConflictsPanel';
import { ModListsPanel } from './ModListsPanel';

const KIND_LABEL: Record<string, string> = {
  mod: 'Мод',
  rp: 'Ресурспак',
  sh: 'Шейдер',
  dp: 'Датапак',
};

const FILTERS: [string, string][] = [
  ['mod', 'Моды'],
  ['rp', 'Ресурспаки'],
  ['sh', 'Шейдеры'],
  ['dp', 'Датапаки'],
];

/** Иконка контента: из архива, иначе с CDN Modrinth, иначе первая буква. */
export const ModIcon = memo(function ModIcon({ item, size }: { item: ContentItem; size: number }) {
  const project = !item.icon && !item.iconUrl && item.source === 'modrinth' ? item.projectId : null;
  const remote = useProjectIcon(project);
  const src = item.icon ? convertFileSrc(item.icon) : item.iconUrl || remote;
  if (!src) {
    const ch = (item.name || '?').trim().charAt(0).toUpperCase() || '?';
    return (
      <div className="mi" style={{ width: size, height: size, fontSize: Math.round(size * 0.42) }}>
        {ch}
      </div>
    );
  }
  return (
    <img
      className="mi"
      src={src}
      alt=""
      width={size}
      height={size}
      loading="lazy"
      style={{ width: size, height: size, objectFit: 'cover' }}
    />
  );
});

export function ContentTab({
  inst,
  onOpenConfigs,
}: {
  inst: Instance;
  /** Переход на вкладку «Сборка» с фильтром конфигов этого мода. */
  onOpenConfigs?: (modName: string) => void;
}) {
  const cq = useStore((s) => s.cq);
  const flt = useStore((s) => s.flt);
  const items = useStore((s) => s.content);
  const loading = useStore(s => s.contentLoading);
  const contentError = useStore((s) => s.contentError);
  const instances = useStore((s) => s.instances);
  const dataRoot = useStore((s) => s.dataRoot);
  const skins = useStore((s) => s.skins);
  const bust = useStore((s) => s.iconBust[inst.id]);
  const theme = useArtTheme();
  const acc = useStore(curAccount);
  const t = useT();
  const [busy, setBusy] = useState(false);
  const [showConflicts, setShowConflicts] = useState(false);
  const [showLists, setShowLists] = useState(false);

  const reload = useCallback(async () => {
    try {
      await loadProfileContent(inst.id);
    } catch (e) {
      useStore.getState().toastMsg(String(e));
    }
  }, [inst.id]);

  const run = useCallback(
    async (fn: () => Promise<void>) => {
      setBusy(true);
      try {
        await fn();
        await reload();
      } catch (e) {
        useStore.getState().toastMsg(String(e));
      } finally {
        setBusy(false);
      }
    },
    [reload],
  );

  const toBrowse = () =>
    useStore.getState().set({ view: 'browse', tgt: inst.id, bt: flt === 'all' ? 'mod' : flt });

  const depsRevision = useRef(0);
  const ownConfirm = useRef<ConfirmReq | null>(null);
  useLayoutEffect(() => () => {
    ++depsRevision.current;
    if (ownConfirm.current && useStore.getState().confirm === ownConfirm.current) answerConfirm(false);
    ownConfirm.current = null;
  }, []);
  const fixDeps = async () => {
    const revision = ++depsRevision.current;
    const current = () => {
      const st = useStore.getState();
      return revision === depsRevision.current && st.view === 'p' && st.sec === 'c' &&
        curInstance(st)?.id === inst.id && curInstance(st)?.gameDir === inst.gameDir;
    };
    setBusy(true);
    try {
      const plan = await api.aiDependencyPlan(inst.id);
      if (!current()) return;
      const lines = [t('Профиль: {name}', { name: inst.name }), plan.note];
      if (plan.updates.length) {
        lines.push(
          ...plan.updates
            .slice(0, 10)
            .map((u) => `${u.name}: ${u.newVersion}`),
        );
        if (plan.updates.length > 10) lines.push(`… +${plan.updates.length - 10}`);
      }
      if (plan.issues.length) {
        lines.push(
          ...plan.issues
            .slice(0, 6)
            .map((i) => `${i.severity === 'error' ? '✕' : '!'} ${i.title}`),
        );
      }
      const pending = askConfirm({
        title: t('ИИ: исправить зависимости'),
        text: lines.join('\n'),
        yes: plan.updates.length ? t('Обновить всё совместимое') : t('Ок'),
        no: t('Отмена'),
      });
      ownConfirm.current = useStore.getState().confirm;
      const ok = await pending;
      if (!current()) return;
      ownConfirm.current = null;
      if (ok && plan.updates.length) {
        const n = await api.applyUpdates(
          inst.id,
          plan.updates,
        );
        if (!current()) return;
        await reload();
        if (current()) useStore.getState().toastMsg(t('Обновлено файлов: {n}', { n }));
      }
    } catch (e) {
      if (current()) useStore.getState().toastMsg(String(e));
    } finally {
      if (current()) setBusy(false);
    }
  };

  const q = cq.toLowerCase();
  const searchText = useMemo(() => items.map(m =>
    [m.name, m.file, m.version].join('\0').toLowerCase(),
  ), [items]);
  const shown = useMemo(() => items.filter((m, n) =>
    (flt === 'all' || m.kind === flt) && (!q || searchText[n].includes(q)),
  ), [items, flt, q, searchText]);

  return (
    <>
      <div className="ct-head">
        <span className="ct-ico">
          {inst.icon || inst.iconPreset ? (
            pi(
              {
                biome: inst.biome,
                icon: iconUrl(dataRoot, inst.id, inst.icon, bust),
                preset: inst.iconPreset,
              },
              40,
              0,
              theme,
            )
          ) : (
            <Avatar name={acc?.name ?? '?'} skin={acc ? skins[acc.id] : null} size={40} />
          )}
        </span>
        <span className="ct-info">
          <b>{inst.name}</b>
          <small>
            {LOADER_LABEL[inst.loader]} {inst.mcVersion}
          </small>
        </span>
        <select
          className="ct-sel"
          value={inst.id}
          onChange={(e) => useStore.getState().set({ sel: e.target.value })}
        >
          {instances.map((x) => (
            <option key={x.id} value={x.id}>
              {x.name}
            </option>
          ))}
        </select>
      </div>

      <div className="row g8" style={{ marginBottom: 14 }}>
        <div style={{ flex: 1 }}>
          <input
            type="text"
            placeholder={t('Поиск по установленному…')}
            value={cq}
            onChange={(e) => useStore.getState().set({ cq: e.target.value })}
          />
        </div>
        <div className="seg">
          {FILTERS.map(([k, l]) => (
            <button
              key={k}
              type="button"
              className={flt === k ? 'on' : ''}
              onClick={() => useStore.getState().set({ flt: k })}
            >
              {t(l)}
            </button>
          ))}
        </div>
        <button className="btn sm" disabled={busy} onClick={() => void fixDeps()}>
          {t('ИИ: зависимости')}
        </button>
        <button
          className={'btn sm' + (showConflicts ? ' pr' : '')}
          onClick={() => setShowConflicts((v) => !v)}
        >
          {t('Конфликты')}
        </button>
        <button
          className={'btn sm' + (showLists ? ' pr' : '')}
          onClick={() => setShowLists((v) => !v)}
        >
          {t('Списки')}
        </button>
        <button className="btn pr" onClick={toBrowse}>
          {t('Добавить')}
        </button>
      </div>
      {showConflicts && <ConflictsPanel inst={inst} onApplied={reload} revision={items} />}
      {showLists && <ModListsPanel inst={inst} onInstalled={reload} />}
      <div className="panel">
        {loading && !items.length ? <p className="hint" role="status">{t('Загрузка…')}</p> : contentError ? <div role="alert">{t('Не удалось загрузить контент')}: {contentError} <button type="button" className="btn sm" onClick={() => void reload()}>{t('Повторить')}</button></div> : shown.length > 0 ? (
          <table>
            <thead>
              <tr>
                <th style={{ width: 64 }} />
                <th>{t('Название')}</th>
                <th>{t('Тип')}</th>
                <th>{t('Версия')}</th>
                <th>{t('Размер')}</th>
                <th style={{ width: 220 }} />
              </tr>
            </thead>
            <tbody>
              {shown.map((m, n) => (
                <ContentRow key={JSON.stringify([m.file, m.enabled])}
                  item={m} index={Math.min(n, 6)} instanceId={inst.id} t={t}
                  run={run} busy={busy} onOpenConfigs={onOpenConfigs} />
              ))}
            </tbody>
          </table>
        ) : (
          <div className="hint" style={{ padding: 40, textAlign: 'center' }}>
            {t('Здесь пока пусто.')}{' '}
            <a style={{ color: 'var(--pri)', cursor: 'pointer' }} onClick={toBrowse}>
              {t('Найти в каталоге')}
            </a>
          </div>
        )}
      </div>
    </>
  );
}

// The staggered entrance animation stops increasing its delay after row 6.
// Keep those later rows stable when an earlier match enters or leaves the list.
const ContentRow = memo(function ContentRow({
  item: m, instanceId, index, t, busy, run, onOpenConfigs,
}: {
  item: ContentItem;
  instanceId: string;
  index: number;
  t: ReturnType<typeof useT>;
  busy: boolean;
  run: (fn: () => Promise<void>) => Promise<void>;
  onOpenConfigs?: (modName: string) => void;
}) {
  return (
    <tr style={{ '--i': index } as CSSProperties}>
      <td>
        <Toggle label={m.name} on={m.enabled} onClick={() => void run(() => api.toggleContent(instanceId, m.file, !m.enabled))} />
      </td>
      <td>
        <div className="row g8">
          <ModIcon item={m} size={32} />
          <b style={{ fontWeight: 500, opacity: m.enabled ? 1 : 0.45 }}>{m.name}</b>
        </div>
      </td>
      <td>
        <span className="lab">{t(KIND_LABEL[m.kind] ?? m.kind)}</span>
      </td>
      <td className="hint">{m.version}</td>
      <td className="hint">{fmtBytes(m.sizeBytes)}</td>
      <td>
        <div className="row g8" style={{ justifyContent: 'flex-end' }}>
          {m.kind === 'mod' && onOpenConfigs && (
            <button
              className="btn sm"
              disabled={busy}
              title={t('Открыть конфиги этого мода')}
              onClick={() => onOpenConfigs(m.name)}
            >
              {t('Конфиги')}
            </button>
          )}
          {m.kind === 'mod' && (
            <button
              className={'btn sm' + (m.isolated ? ' pr' : '')}
              disabled={busy}
              title={t('Изолировать этот мод')}
              onClick={() => void run(() => api.toggleIsolation(instanceId, m.file, !m.isolated))}
            >
              {m.isolated ? t('Изолирован') : t('Изолировать')}
            </button>
          )}
          <button className="btn sm" disabled={busy} onClick={() => void run(() => api.removeContent(instanceId, m.file, m.enabled))}>
            {t('Удалить')}
          </button>
        </div>
      </td>
    </tr>
  );
});
