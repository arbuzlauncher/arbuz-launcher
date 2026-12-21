// Вкладка «Сборка»: всё для модпака — описание, проверка, конфиги и экспорт.
import { useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import { convertFileSrc } from '@tauri-apps/api/core';
import {
  api,
  type ConfigCheck,
  type ConfigDoc,
  type ConfigEntry,
  type ConfigVersion,
  type Instance,
  type PackInfo,
  type PackIssue,
  type PackManifest,
} from '../lib/api';
import { fmtBytes } from '../lib/format';
import { exportPackAs, packFilesBusy, usePackFilesBusy, withPackFiles } from '../lib/packExport';
import { useT } from '../lib/i18n';
import { LOADER_LABEL } from '../lib/labels';
import { curInstance, useStore } from '../store';
import { ServerPackCard } from './ServerPackCard';

const baseName = (p: string) => p.split('/').pop() ?? p;
const dirName = (p: string) => p.split('/').slice(0, -1).join('/');

const SEV_MARK: Record<string, string> = { error: '!', warn: '?', info: 'i' };

interface ConfigDraft { baseline: string; text: string }
const configDrafts = new Map<string, Map<string, ConfigDraft>>();

function putDraft(scope: string, path: string, value: ConfigDraft | null) {
  const drafts = configDrafts.get(scope);
  if (!value) {
    drafts?.delete(path);
    if (!drafts?.size) configDrafts.delete(scope);
    return;
  }
  if (drafts) drafts.set(path, value);
  else configDrafts.set(scope, new Map([[path, value]]));
}

/**
 * Вкладка «Сборка» профиля.
 *
 * `initialMod` — имя мода, по которому нужно сразу отфильтровать конфиги
 * (кнопка «Конфиги» в списке контента).
 */
export function PackTab({ inst, initialMod }: { inst: Instance; initialMod: string | null }) {
  const t = useT();
  const dataRoot = useStore((s) => s.dataRoot);
  const toast = (m: string) => useStore.getState().toastMsg(m);

  const [info, setInfo] = useState<PackInfo | null>(null);
  const [form, setForm] = useState<PackManifest | null>(null);
  const [busy, setBusy] = useState(true);
  const [saving, setSaving] = useState(false);

  const [cfgs, setCfgs] = useState<ConfigEntry[] | null>(null);
  const [search, setSearch] = useState(initialMod ?? '');
  const [sel, setSel] = useState<string | null>(null);
  const [doc, setDoc] = useState<ConfigDoc | null>(null);
  const [text, setText] = useState('');
  const [docBusy, setDocBusy] = useState(false);
  const [diskVersion, setDiskVersion] = useState<ConfigDoc | null>(null);
  const [syntax, setSyntax] = useState<ConfigCheck | null>(null);
  const [history, setHistory] = useState<ConfigVersion[] | null>(null);
  const [diff, setDiff] = useState<{ stamp: number; text: string } | null>(null);

  const [issues, setIssues] = useState<PackIssue[] | null>(null);
  const [checking, setChecking] = useState(false);
  const [checkError, setCheckError] = useState<string | null>(null);
  const [exporting, setExporting] = useState<string | null>(null);

  // Keep the draft and the version it was based on across tab switches.
  // Never reuse a dirty draft in a different profile or game directory.
  const draftScope = JSON.stringify([inst.id, inst.gameDir ?? null]);
  const filesBusy = usePackFilesBusy(inst.id);
  const draftFor = (path: string) => configDrafts.get(draftScope)?.get(path);
  const configRequest = useRef(0);
  const editVersion = useRef(0);
  const changeText = (next: string) => {
    editVersion.current++;
    if (doc) {
      const baseline = draftFor(doc.path)?.baseline ?? doc.content;
      putDraft(draftScope, doc.path, next === baseline && !packFilesBusy(inst.id) && !diskVersion
        ? null : { baseline, text: next });
    }
    setText(next);
  };
  const taRef = useRef<HTMLTextAreaElement>(null);
  const gutRef = useRef<HTMLDivElement>(null);

  const load = useCallback(async () => {
    setBusy(true);
    try {
      const [i, c] = await Promise.all([api.packInfo(inst.id), api.packConfigs(inst.id)]);
      setInfo(i);
      setForm(i.manifest);
      setCfgs(c);
    } catch (e) {
      toast(String(e));
    } finally {
      setBusy(false);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [inst.id]);

  useEffect(() => {
    void load();
  }, [load]);

  // Пришли из «Контента» по кнопке «Конфиги» — фильтруем список.
  useEffect(() => {
    setSearch(initialMod ?? '');
  }, [initialMod]);
  useEffect(() => () => { ++configRequest.current; }, []);

  const filtered = useMemo(() => {
    const q = search.trim().toLowerCase();
    const list = cfgs ?? [];
    if (!q) return list;
    return list.filter(
      (c) =>
        c.path.toLowerCase().includes(q) ||
        (c.modName ?? '').toLowerCase().includes(q) ||
        (c.modId ?? '').toLowerCase().includes(q),
    );
  }, [cfgs, search]);

  const openCfg = async (path: string) => {
    // Don't reload the current file, or navigate away during its disk write.
    // Failed reads can still be retried by selecting the same row.
    if ((sel === path && (doc || docBusy)) || (doc && docBusy)) return;
    const request = ++configRequest.current;
    setSel(path);
    setDoc(null);
    setDiskVersion(null);
    setDocBusy(true);
    try {
      const d = await api.readPackConfig(inst.id, path);
      if (configRequest.current !== request) return;
      const draft = draftFor(path);
      setDoc(d);
      setText(draft?.text ?? d.content);
      if (draft?.text === d.content) putDraft(draftScope, path, null);
      else if (draft && draft.baseline !== d.content) setDiskVersion(d);
      setSyntax(null);
      setHistory(null);
      setDiff(null);
    } catch (e) {
      if (configRequest.current === request) toast(String(e));
    } finally {
      if (configRequest.current === request) setDocBusy(false);
    }
  };

  const dirty = doc !== null && (text !== doc.content || diskVersion !== null);

  // Проверяем синтаксис на бэкенде (JSON/TOML/свойства) с небольшой задержкой.
  useEffect(() => {
    if (!doc) {
      setSyntax(null);
      return;
    }
    let alive = true;
    const timer = setTimeout(() => {
      void api
        .validatePackConfig(doc.path, text)
        .then((r) => {
          if (alive) setSyntax(r);
        })
        .catch(() => {
          if (alive) setSyntax(null);
        });
    }, 350);
    return () => {
      alive = false;
      clearTimeout(timer);
    };
  }, [doc, text]);

  const syntaxError = syntax && !syntax.ok ? syntax.message : null;

  const lines = useMemo(() => text.split('\n'), [text]);

  const acknowledgeConfig = (next: ConfigDoc, baseline: string, sent: ConfigDraft | undefined, editUnchanged: boolean) => {
    // Update the shared baseline even if the request completed after the editor
    // unmounted, but never drop a newer user edit.
    const pending = draftFor(next.path);
    if (pending && pending.baseline === baseline) {
      if ((editUnchanged && pending === sent) || pending.text === next.content) putDraft(draftScope, next.path, null);
      else putDraft(draftScope, next.path, { ...pending, baseline: next.content });
    }
  };

  const showCurrentDisk = async (previous: ConfigDoc, baseline: string, stillHere: () => boolean) => {
    try {
      const latest = await api.readPackConfig(inst.id, previous.path);
      if (stillHere() && latest.content !== baseline &&
          latest.binding.gameDir === previous.binding.gameDir &&
          latest.binding.gameDirBinding === previous.binding.gameDirBinding) setDiskVersion(latest);
    } catch { /* The original save/restore error remains visible via its toast. */ }
  };

  const onWriteError = async (error: unknown, previous: ConfigDoc, baseline: string, stillHere: () => boolean) => {
    // A folder change remounts this tab. The same profile still needs the rejection.
    if (stillHere() || curInstance(useStore.getState())?.id === inst.id) toast(String(error));
    if (stillHere()) await showCurrentDisk(previous, baseline, stillHere);
  };

  const saveCfg = async () => {
    if (!doc || diskVersion || packFilesBusy(inst.id)) return;
    const sent = draftFor(doc.path);
    const baseline = sent?.baseline ?? doc.content;
    const request = ++configRequest.current;
    const revision = editVersion.current;
    const sameDoc = () => configRequest.current === request;
    const sameDraft = () => editVersion.current === revision;
    setDocBusy(true);
    try {
      await withPackFiles(inst.id, async () => {
        const v = await api.validatePackConfig(doc.path, text);
        if (sameDoc() && sameDraft()) setSyntax(v);
        if (!v.ok) {
          if (sameDoc() && sameDraft()) toast(v.message);
          return;
        }
        const d = await api.savePackConfig(inst.id, doc.path, text, baseline, doc.binding);
        acknowledgeConfig(d, baseline, sent, sameDraft());
        if (!sameDoc()) return;
        setDoc(d);
        if (sameDraft()) setText(d.content);
        setHistory(null);
        setDiff(null);
        toast(t('Сохранено: {f}', { f: d.path }));
      });
    } catch (e) {
      await onWriteError(e, doc, baseline, sameDoc);
    } finally {
      if (sameDoc()) setDocBusy(false);
    }
  };

  const restoreCfg = async () => {
    if (!doc || diskVersion || packFilesBusy(inst.id)) return;
    const sent = draftFor(doc.path);
    const baseline = sent?.baseline ?? doc.content;
    const request = ++configRequest.current;
    const revision = editVersion.current;
    const sameDoc = () => configRequest.current === request;
    const sameDraft = () => editVersion.current === revision;
    setDocBusy(true);
    try {
      const d = await withPackFiles(inst.id, () => api.restorePackConfig(inst.id, doc.path, baseline, doc.binding));
      acknowledgeConfig(d, baseline, sent, sameDraft());
      if (!sameDoc()) return;
      setDoc(d);
      if (sameDraft()) setText(d.content);
      setHistory(null);
      setDiff(null);
      toast(t('Откатили из резервной копии'));
    } catch (e) {
      await onWriteError(e, doc, baseline, sameDoc);
    } finally {
      if (sameDoc()) setDocBusy(false);
    }
  };

  const acceptDiskBaseline = () => {
    if (!diskVersion) return;
    putDraft(draftScope, diskVersion.path, text === diskVersion.content ? null
      : { baseline: diskVersion.content, text });
    setDoc(diskVersion);
    setDiskVersion(null);
  };

  const openHistory = async () => {
    if (!doc) return;
    const request = ++configRequest.current;
    const revision = editVersion.current;
    const fresh = () => configRequest.current === request && editVersion.current === revision;
    setDocBusy(true);
    try {
      const result = await api.packConfigHistory(inst.id, doc.path); if (!fresh()) return; setHistory(result);
      setDiff(null);
    } catch (e) {
      if (fresh()) toast(String(e));
    } finally {
      if (configRequest.current === request) setDocBusy(false);
    }
  };

  const showDiff = async (stamp: number) => {
    if (!doc) return;
    const request = ++configRequest.current;
    const revision = editVersion.current;
    const fresh = () => configRequest.current === request && editVersion.current === revision;
    try {
      const result = await api.packConfigDiff(inst.id, doc.path, stamp); if (fresh()) setDiff({stamp, text: result});
    } catch (e) {
      if (fresh()) toast(String(e));
    }
  };

  const loadVersion = async (stamp: number) => {
    if (!doc) return;
    const request = ++configRequest.current;
    const revision = editVersion.current;
    const fresh = () => configRequest.current === request && editVersion.current === revision;
    try {
      const result = await api.packConfigVersion(inst.id, doc.path, stamp); if (!fresh()) return; changeText(result);
      setDiff(null);
      toast(t('Версия загружена в редактор — нажмите «Сохранить»'));
    } catch (e) {
      if (fresh()) toast(String(e));
    }
  };

  const fmtStamp = (ms: number) => {
    const d = new Date(ms);
    const p = (n: number) => String(n).padStart(2, '0');
    return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`;
  };

  const formatJson = () => {
    if (!doc || !doc.path.toLowerCase().endsWith('.json')) return;
    try {
      changeText(JSON.stringify(JSON.parse(text), null, 2));
    } catch {
      /* ошибку покажет проверка синтаксиса */
    }
  };

  const saveInfo = async () => {
    if (!form || saving) return;
    setSaving(true);
    try {
      const i = await api.savePackInfo(inst.id, form);
      setInfo(i);
      // Keep any edits made after this exact snapshot was sent.
      setForm((draft) => draft === form ? i.manifest : draft);
      toast(t('Сборка сохранена'));
    } catch (e) {
      toast(String(e));
    } finally {
      setSaving(false);
    }
  };

  const check = async () => {
    setChecking(true);
    setIssues(null);
    setCheckError(null);
    try {
      setIssues(await api.validatePack(inst.id));
    } catch (e) {
      setCheckError(String(e));
    } finally {
      setChecking(false);
    }
  };

  const manifestDirty = !!form && !!info && (Object.keys(form) as (keyof PackManifest)[])
    .some(field => form[field] !== info.manifest[field]);
  const configDirty = dirty || [...(configDrafts.get(draftScope)?.values() ?? [])].some(d => d.text !== d.baseline);
  const exportDisabled = saving || manifestDirty || docBusy || configDirty || filesBusy || !!exporting;
  const doExport = async (fmt: 'mrpack' | 'zip' | 'mmc') => {
    if (!info || exportDisabled) return;
    setExporting(fmt);
    try {
      const r = await exportPackAs(inst, fmt, {
        manifest: info.manifest,
        dir: dataRoot,
      });
      if (!r) return;
      toast(t('Экспортировано файлов: {n} ({size})', { n: r.files, size: fmtBytes(r.bytes) }));
    } catch (e) {
      toast(String(e));
    } finally {
      setExporting(null);
    }
  };

  const tabEscaped = useRef(false);
  const onKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.key === 'Escape') { tabEscaped.current = true; return; }
    if (e.key !== 'Tab' || e.ctrlKey || e.altKey || e.metaKey || tabEscaped.current) return;
    const el = e.currentTarget;
    const start = el.selectionStart, end = el.selectionEnd;
    // Shift+Tab with no selection is always a normal backwards focus move.
    if (e.shiftKey && start === end) return;
    e.preventDefault();
    let next: string, a: number, b: number;
    if (start === end) {
      next = text.slice(0, start) + '  ' + text.slice(start);
      a = b = start + 2;
    } else {
      const lineStart = start === 0 ? 0 : text.lastIndexOf('\n', start - 1) + 1;
      const selectedEnd = text.charAt(end - 1) === '\n' ? end - 1 : end;
      const at = text.indexOf('\n', selectedEnd), lineEnd = at === -1 ? text.length : at;
      const block = text.slice(lineStart, lineEnd);
      let offset = lineStart, da = 0, db = 0;
      const updated = block.split('\n').map((line) => {
        const remove = e.shiftKey ? (line.match(/^(?: {1,2}|\t)/)?.[0].length ?? 0) : 0;
        const adjustment = (pos: number) => e.shiftKey ? -Math.min(remove, Math.max(0, pos - offset)) : (pos >= offset ? 2 : 0);
        if (start > offset) da += adjustment(start);
        if (end > offset) db += adjustment(end);
        offset += line.length + 1;
        return e.shiftKey ? line.slice(remove) : '  ' + line;
      }).join('\n');
      next = text.slice(0, lineStart) + updated + text.slice(lineEnd);
      a = start + da; b = end + db;
    }
    const direction = el.selectionDirection;
    if (next !== text) changeText(next);
    requestAnimationFrame(() => { if (el.isConnected && el.value === next) el.setSelectionRange(a, b, direction); });
  };

  const syncScroll = () => {
    if (gutRef.current && taRef.current) {
      gutRef.current.scrollTop = taRef.current.scrollTop;
    }
  };

  if (busy && !info) {
    return <div className="hint">{t('Загружаю сборку…')}</div>;
  }
  if (!info || !form) {
    return <div className="row g8">
      <span className="hint" role="alert">{t('Не удалось загрузить сборку')}</span>
      <button type="button" className="btn sm" onClick={() => void load()}>{t('Повторить')}</button>
    </div>;
  }

  const set = (patch: Partial<PackManifest>) => setForm({ ...form, ...patch });

  return (
    <div className="pk">
      <div className="pk-head">
        <div className="pk-icon">
          {info.icon ? (
            <img src={convertFileSrc(info.icon)} alt="" />
          ) : (
            <span>{(form.name || info.name).trim().charAt(0).toUpperCase() || '?'}</span>
          )}
        </div>
        <div style={{ flex: 1, minWidth: 0 }}>
          <div className="row g8" style={{ justifyContent: 'space-between', alignItems: 'flex-start' }}>
            <div style={{ minWidth: 0 }}>
              <div className="pk-title">{form.name || info.name}</div>
              <div className="hint">
                {LOADER_LABEL[info.loader as keyof typeof LOADER_LABEL] ?? info.loader}{' '}
                {info.mcVersion}
                {info.loaderVersion ? ` · ${info.loaderVersion}` : ''}
              </div>
            </div>
            <button
              className="btn sm"
              onClick={() => void api.openPackConfigs(inst.id).catch((e) => toast(String(e)))}
            >
              {t('Открыть папку config')}
            </button>
          </div>
          <div className="pk-stats">
            <div className="pk-stat">
              <b>{info.mods}</b>
              {t('модов')}
            </div>
            <div className="pk-stat">
              <b>{info.configs}</b>
              {t('конфигов')}
            </div>
            <div className="pk-stat">
              <b>{fmtBytes(info.sizeBytes)}</b>
              {t('размер')}
            </div>
            <div className="pk-stat">
              <b>{Math.max(0, info.modsTotal - info.mods)}</b>
              {t('выключено')}
            </div>
          </div>
        </div>
      </div>

      <h2 style={{ marginTop: 22 }}>{t('Описание сборки')}</h2>
      <div className="two">
        <div>
          <label className="l">{t('Название')}</label>
          <input type="text" value={form.name} onChange={(e) => set({ name: e.target.value })} />
        </div>
        <div>
          <label className="l">{t('Версия')}</label>
          <input
            type="text"
            placeholder="1.0.0"
            value={form.version}
            onChange={(e) => set({ version: e.target.value })}
          />
        </div>
      </div>
      <div className="two">
        <div>
          <label className="l">{t('Автор')}</label>
          <input type="text" value={form.author} onChange={(e) => set({ author: e.target.value })} />
        </div>
        <div>
          <label className="l">{t('Коротко')}</label>
          <input
            type="text"
            placeholder={t('О чём эта сборка')}
            value={form.summary}
            onChange={(e) => set({ summary: e.target.value })}
          />
        </div>
      </div>
      <label className="l">{t('Описание')}</label>
      <textarea
        value={form.description}
        placeholder={t('Полное описание: моды, настройки, для кого сборка')}
        style={{ minHeight: 92 }}
        onChange={(e) => set({ description: e.target.value })}
      />
      <div className="row g8" style={{ justifyContent: 'flex-end', marginTop: 10 }}>
        <button className="btn" disabled={saving} onClick={() => setForm(info.manifest)}>
          {t('Отменить')}
        </button>
        <button className="btn pr" disabled={saving} onClick={() => void saveInfo()}>
          {saving ? t('Сохраняю…') : t('Сохранить сборку')}
        </button>
      </div>

      <div className="pk-card">
        <div className="row g8" style={{ justifyContent: 'space-between' }}>
          <div>
            <b>{t('Проверка сборки')}</b>
            <div className="hint">{t('Дубликаты, версии модов, память, зависимости и Java')}</div>
          </div>
          <button className="btn sm" disabled={checking} onClick={() => void check()}>
            {checking ? t('Проверяю…') : t('Проверить')}
          </button>
        </div>
        {checkError !== null && <div role="alert" className="ai-err">{t('Проверку не удалось завершить.')} {checkError}</div>}
        {issues && issues.length === 0 && (
          <div className="pk-ok">{t('Ошибок не найдено — сборка выглядит целой.')}</div>
        )}
        {issues && issues.length > 0 && (
          <div className="pk-issues">
            {issues.map((x, i) => (
              <div key={i} className={'pk-issue ' + x.severity}>
                <span className="sev">{SEV_MARK[x.severity] ?? 'i'}</span>
                <div style={{ minWidth: 0 }}>
                  <b>{x.title}</b>
                  <div className="hint">{x.detail}</div>
                </div>
              </div>
            ))}
          </div>
        )}
      </div>

      <div className="pk-card">
        <div className="row g8" style={{ justifyContent: 'space-between', marginBottom: 10 }}>
          <div>
            <b>{t('Конфиги модов')}</b>
            <div className="hint">
              {t('Файлы из config/ и defaultconfigs/. При сохранении создаётся .bak')}
            </div>
          </div>
          <a
            className="hint"
            style={{ cursor: 'pointer', color: 'var(--pri)' }}
            onClick={() => setSearch('')}
          >
            {t('Показать все')}
          </a>
        </div>

        <div className="pk-cfg">
          <div className="pk-cfg-list">
            <input
              type="text"
              placeholder={t('Поиск по моду или файлу…')}
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              style={{ marginBottom: 6 }}
            />
            {cfgs === null && (
              <div className="hint" style={{ padding: 10 }}>
                {t('Сканирую конфиги…')}
              </div>
            )}
            {cfgs && filtered.length === 0 && (
              <div className="hint" style={{ padding: 10 }}>
                {initialMod
                  ? t('У этого мода нет файлов конфигурации.')
                  : t('Ничего не найдено.')}
              </div>
            )}
            {filtered.map((c) => (
              <button
                key={c.path}
                type="button"
                className={'pk-cfg-item' + (sel === c.path ? ' on' : '')}
                disabled={docBusy && doc !== null}
                onClick={() => void openCfg(c.path)}
              >
                <b>{baseName(c.path)}</b>
                <span>
                  {c.modName ?? dirName(c.path)} · {fmtBytes(c.size)}
                </span>
              </button>
            ))}
          </div>

          <div className="pk-editor">
            {!doc ? (
              <div className="pk-empty">
                {docBusy ? t('Открываю…') : t('Выберите файл слева — он откроется здесь.')}
              </div>
            ) : (
              <>
                <div className="pk-editor-bar">
                  <span className="path" title={doc.path}>
                    {doc.path}
                  </span>
                  {doc.path.toLowerCase().endsWith('.json') && (
                    <button className="btn sm" onClick={formatJson}>
                      {t('Формат')}
                    </button>
                  )}
                  <button className="btn sm" disabled={docBusy} onClick={() => void openHistory()}>
                    {t('История')}
                  </button>
                  {doc.hasBackup && (
                    <button className="btn sm" disabled={docBusy || filesBusy || !!diskVersion} onClick={() => void restoreCfg()}>
                      {t('Откатить')}
                    </button>
                  )}
                  <button
                    className="btn sm pr"
                    disabled={docBusy || filesBusy || !dirty || !!syntaxError || !!diskVersion}
                    onClick={() => void saveCfg()}
                  >
                    {dirty ? t('Сохранить') : t('Сохранено')}
                  </button>
                </div>
                {syntax && (
                  <div className={syntax.ok ? 'pk-check ok' : 'pk-check err'}>{syntax.message}</div>
                )}
                {diskVersion && (
                  <div className="pk-history">
                    <div role="alert">{t('Файл изменился на диске. Черновик сохранён, запись приостановлена.')}</div>
                    <details>
                      <summary>{t('Текущая версия на диске')}</summary>
                      <pre className="pk-diff">{diskVersion.content}</pre>
                      <button className="btn sm" type="button" onClick={acceptDiskBaseline}>
                        {t('Использовать текущую версию как основу, оставить черновик')}
                      </button>
                    </details>
                  </div>
                )}
                {history && (
                  <div className="pk-history">
                    <div className="row g8" style={{ alignItems: 'center' }}>
                      <b>{t('История изменений')}</b>
                      <span className="hint">{history.length}</span>
                      <button className="btn sm" onClick={() => setHistory(null)}>
                        {t('Закрыть')}
                      </button>
                    </div>
                    {history.length === 0 ? (
                      <div className="hint">{t('Сохранённых версий пока нет.')}</div>
                    ) : (
                      history.map((v) => (
                        <div className="pk-hist-row" key={v.stamp}>
                          <span>{fmtStamp(v.stamp)}</span>
                          <span className="hint">{fmtBytes(v.size)}</span>
                          <button className="btn sm" disabled={docBusy} onClick={() => void showDiff(v.stamp)}>
                            Diff
                          </button>
                          <button className="btn sm" disabled={docBusy} onClick={() => void loadVersion(v.stamp)}>
                            {t('Загрузить')}
                          </button>
                        </div>
                      ))
                    )}
                    {diff && (
                      <pre className="pk-diff" aria-label={t('Различия')}>
                        {diff.text}
                      </pre>
                    )}
                  </div>
                )}
                <div className="pk-code-wrap">
                  {lines.length <= 4000 && (
                    <div className="pk-lines" ref={gutRef}>
                      {lines.map((_, i) => (
                        <div key={i}>{i + 1}</div>
                      ))}
                    </div>
                  )}
                  <textarea
                    ref={taRef}
                    className="pk-code"
                    value={text}
                    spellCheck={false}
                    aria-label={t('Редактор конфига')}
                    aria-describedby="pack-editor-keyboard"
                    onFocus={() => { tabEscaped.current = false; }}
                    onChange={(e) => changeText(e.target.value)}
                    onKeyDown={onKeyDown}
                    onScroll={syncScroll}
                  />
                </div>
                <div className="hint" id="pack-editor-keyboard">{t('Tab: отступ. Escape, затем Tab: выйти из редактора.')}</div>
                <div className="pk-editor-foot">
                  <span className="hint">
                    {lines.length} {t('строк')} · {fmtBytes(text.length)}
                    {dirty ? ` · ${t('не сохранено')}` : ''}
                  </span>
                </div>
              </>
            )}
          </div>
        </div>
      </div>

      <div className="pk-card">
        <b>{t('Экспорт')}</b>
        <div className="hint" style={{ marginTop: 4 }}>
          {t(
            '.mrpack — формат Modrinth: моды скачиваются по ссылкам, конфиги внутри архива. .zip — формат CurseForge (manifest.json + overrides). MultiMC/Prism .zip — instance.cfg, mmc-pack.json и папка .minecraft, такой архив импортируется в Prism и MultiMC.',
          )}
        </div>
        {(manifestDirty || configDirty) && <div className="hint" role="status">{t('Сохраните изменения сборки перед экспортом.')}</div>}
        <div className="row g8" style={{ marginTop: 12, flexWrap: 'wrap' }}>
          <button className="btn pr" disabled={exportDisabled} onClick={() => void doExport('mrpack')}>
            {exporting === 'mrpack' ? t('Экспортирую…') : t('Экспорт Modrinth .mrpack')}
          </button>
          <button className="btn" disabled={exportDisabled} onClick={() => void doExport('zip')}>
            {exporting === 'zip' ? t('Экспортирую…') : t('Экспорт CurseForge .zip')}
          </button>
          <button className="btn" disabled={exportDisabled} onClick={() => void doExport('mmc')}>
            {exporting === 'mmc' ? t('Экспортирую…') : t('Экспорт MultiMC/Prism .zip')}
          </button>
        </div>
      </div>
      <ServerPackCard inst={inst} configsPending={docBusy || configDirty} />
    </div>
  );
}
