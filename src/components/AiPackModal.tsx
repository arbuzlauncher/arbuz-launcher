import { useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { api, type Loader, type PackPlan, type PlanItem } from '../lib/api';
import { useDialogFocus } from '../lib/dialog-focus';
import { useT } from '../lib/i18n';
import { LOADER_LABEL } from '../lib/labels';
import { useVersionCatalog, applyInstanceIcon, refreshInstances, useStore } from '../store';

const LOADERS: Loader[] = ['fabric', 'neoforge', 'forge', 'quilt'];

function fmtDl(n: number): string {
  if (n >= 1_000_000) return (n / 1_000_000).toFixed(1).replace(/\.0$/, '') + 'M';
  if (n >= 1_000) return (n / 1_000).toFixed(1).replace(/\.0$/, '') + 'k';
  return String(n);
}

const key = (i: PlanItem): string => i.source + ':' + i.id;

export function AiPackModal({ open, onClose }: { open: boolean; onClose: () => void }) {
  const t = useT();
  useVersionCatalog(open);
  const versions = useStore((s) => s.versions);
  const enabled = useStore((s) => s.config.aiBuilder);
  const cfgModel = useStore((s) => s.config.aiPackModel);
  const cfgProvider = useStore((s) => s.config.aiProvider);

  const [phase, setPhase] = useState<'form' | 'plan' | 'build' | 'incomplete'>('form');
  const [prompt, setPrompt] = useState('');
  const [mc, setMc] = useState('');
  const [loader, setLoader] = useState<Loader>('fabric');
  const [limit, setLimit] = useState('');
  const [source, setSource] = useState('');
  const [models, setModels] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const [plan, setPlan] = useState<PackPlan | null>(null);
  const [name, setName] = useState('');
  const [desc, setDesc] = useState('');
  const [off, setOff] = useState<Record<string, boolean>>({});
  const [done, setDone] = useState(0);
  const [total, setTotal] = useState(0);
  const [cur, setCur] = useState('');
  const [fails, setFails] = useState<string[]>([]);
  const [target, setTarget] = useState<string | null>(null);
  const [remaining, setRemaining] = useState<PlanItem[]>([]);
  const working = useRef(false);
  const dialog = useRef<HTMLDivElement>(null);
  const field = useId();
  const visible = open && enabled;
  const dismiss = () => {
    if (!working.current && !busy && phase !== 'build' && phase !== 'incomplete') onClose();
  };
  useDialogFocus(dialog, visible, dismiss);
  // Phase changes replace controls. Keep the focus inside even when a focused
  // submit button is removed or the progress screen has no focusable control.
  useLayoutEffect(() => {
    const panel = dialog.current;
    if (visible && panel && !panel.contains(document.activeElement)) {
      (panel.querySelector<HTMLElement>('[data-dialog-initial]') ?? panel).focus({ preventScroll: true });
    }
  }, [visible, phase]);

  useEffect(() => {
    if (open) return;
    setPhase('form');
    setPlan(null);
    setErr(null);
    setFails([]);
    setTarget(null);
    setRemaining([]);
    setDone(0);
    setTotal(0);
    setCur('');
  }, [open]);

  // Preferences seed a fresh draft once per opening, not on model changes.
  useEffect(() => {
    if (!visible) return;
    const cfg = useStore.getState().config;
    setLimit(cfg.aiPackLimit > 0 ? String(cfg.aiPackLimit) : '');
    setSource(cfg.aiPackSource);
  }, [visible]);

  useEffect(() => {
    if (!visible) return;
    let active = true;
    setModels([]);
    void api.aiModels().then(list => { if (active) setModels(list); }).catch(() => {});
    return () => { active = false; };
  }, [visible, cfgProvider]);

  if (!visible) return null;

  const releases = versions.filter((v) => v.kind === 'release').slice(0, 80);

  const picked = (list: PlanItem[]): PlanItem[] => list.filter((i) => !off[key(i)]);
  const all = plan ? [...plan.mods, ...plan.resourcepacks, ...plan.shaders] : [];
  const chosen = picked(all);

  const makePlan = async () => {
    if (working.current) return;
    if (prompt.trim().length < 4) {
      setErr(t('Опишите сборку хотя бы одним предложением'));
      return;
    }
    working.current = true;
    setBusy(true);
    setErr(null);
    try {
      const n = parseInt(limit, 10);
      const lim = Number.isFinite(n) && n > 0 ? Math.min(200, n) : null;
      const p = await api.aiPackPlan(
        prompt.trim(),
        useStore.getState().config.lang,
        mc || null,
        loader,
        lim,
        source || null,
        cfgModel || null,
      );
      setPlan(p);
      setName(p.name);
      setDesc(p.description);
      setOff({});
      setPhase('plan');
    } catch (e) {
      setErr(String(e));
    } finally {
      working.current = false;
      setBusy(false);
    }
  };

  const openTarget = (id: string) => {
    useStore.getState().set({ view: 'p', sel: id, sec: 'g' });
    onClose();
  };

  const build = async () => {
    if (!plan || working.current) return;
    working.current = true;
    const items = target ? remaining : chosen;
    const completedBefore = chosen.length - items.length;
    const profile = name.trim() || t('Новая сборка');
    let id = target;
    let attempted = 0;
    const retry: PlanItem[] = [];
    setPhase('build');
    setErr(null);
    setFails([]);
    setDone(completedBefore);
    setTotal(chosen.length);
    setCur('');
    try {
      if (!id) {
        const inst = await api.createInstance(profile, plan.mcVersion, plan.loader as Loader);
        id = inst.id;
        setTarget(id);
        const st = useStore.getState();
        st.set({ instances: [...st.instances.filter(i => i.id !== id), inst] });
      }
      for (const it of items) {
        setCur(it.title);
        try {
          await api.installCatalogItem(id, it.source, it.id, it.kind, null);
        } catch (e) {
          retry.push(it);
          setFails((f) => [...f, it.title + ': ' + String(e)]);
        }
        ++attempted;
        setDone(completedBefore + attempted - retry.length);
      }
      setRemaining(retry);
      if (retry.length) {
        setPhase('incomplete');
        return;
      }
      // Never publish the planned manifest as if failed downloads succeeded.
      await api.savePackInfo(id, {
        name: profile, version: '1.0.0', author: '', summary: plan.summary, description: desc, icon: null,
      });
      const icon = chosen.find(i => i.iconUrl)?.iconUrl;
      if (icon) {
        try { applyInstanceIcon(await api.setInstanceIconUrl(id, icon)); } catch { /* optional artwork */ }
      }
      await refreshInstances().catch(() => {});
      const st = useStore.getState();
      st.toastMsg(t('Сборка готова: {name}', { name: profile }));
      openTarget(id);
    } catch (e) {
      // If the profile already exists, keep using it on retry, including when
      // only saving the manifest failed. Never recreate the profile or its successful files.
      setRemaining([...retry, ...items.slice(attempted)]);
      setErr(String(e));
      setPhase(id ? 'incomplete' : 'plan');
    } finally {
      setCur('');
      working.current = false;
    }
  };

  const row = (it: PlanItem) => {
    const excluded = !!off[key(it)];
    return (
      <label className={'ai-item' + (excluded ? ' off' : '')} key={key(it)}>
        <input
          type="checkbox"
          checked={!excluded}
          onChange={() => setOff((o) => ({ ...o, [key(it)]: !excluded }))}
        />
        {it.iconUrl ? (
          <img className="ai-ico" src={it.iconUrl} alt="" loading="lazy" />
        ) : (
          <span className="ai-ico" />
        )}
        <span className="ai-tx">
          <b>{it.title}</b>
          <small>
            {it.author}
            {it.why ? ' · ' + it.why : ''}
          </small>
        </span>
        <span className={'ai-src s-' + it.source} title={it.source}>
          {it.source === 'modrinth' ? 'Modrinth' : 'CurseForge'}
        </span>
        <span className="ai-dl">{fmtDl(it.downloads)}</span>
      </label>
    );
  };

  const pct = total ? Math.round((done / total) * 100) : 0;

  return (
    <div
      className="ov"
      onClick={(e) => {
        if (e.target === e.currentTarget) dismiss();
      }}
    >
      <div ref={dialog} className="mod ai-mod" role="dialog" aria-modal="true"
        aria-labelledby={field + '-title'} aria-busy={busy || phase === 'build'} tabIndex={-1}>
        <div className="r">
          {phase === 'form' && (
            <>
              <h2 id={field + '-title'}>{t('ИИ-сборка')}</h2>
              <p className="hint" style={{ marginBottom: 12 }}>
                {t('Опишите сборку словами — ассистент подберёт моды, ресурс-паки и шейдеры и поставит их в новый профиль.')}
              </p>

              <label className="l" htmlFor={field + '-prompt'}>{t('Что за сборка?')}</label>
              <textarea
                id={field + '-prompt'} data-dialog-initial
                className="ai-prompt"
                rows={4}
                value={prompt}
                onChange={(e) => setPrompt(e.target.value)}
                placeholder={t('Например: магическая сборка на 1.20.1 для слабого ноутбука, с квестами и без лишнего')}
              />

              <div className="ai-row">
                <div>
                  <label className="l" htmlFor={field + '-minecraft'}>{t('Версия Minecraft')}</label>
                  <select id={field + '-minecraft'} value={mc} onChange={(e) => setMc(e.target.value)}>
                    <option value="">{t('Подберёт сам')}</option>
                    {releases.map((v) => (
                      <option key={v.id} value={v.id}>
                        {v.id}
                      </option>
                    ))}
                  </select>
                </div>
                <div>
                  <label className="l" htmlFor={field + '-loader'}>{t('Загрузчик')}</label>
                  <select id={field + '-loader'} value={loader} onChange={(e) => setLoader(e.target.value as Loader)}>
                    {LOADERS.map((l) => (
                      <option key={l} value={l}>
                        {LOADER_LABEL[l]}
                      </option>
                    ))}
                  </select>
                </div>
              </div>

              <div className="ai-row">
                <div>
                  <label className="l" htmlFor={field + '-limit'}>{t('Лимит модов')}</label>
                  <input
                    id={field + '-limit'} type="number"
                    min={1}
                    max={200}
                    value={limit}
                    onChange={(e) => setLimit(e.target.value)}
                    placeholder={t('Без ограничения')}
                  />
                </div>
                <div>
                  <label className="l" htmlFor={field + '-source'}>{t('Источник модов')}</label>
                  <select id={field + '-source'} value={source} onChange={(e) => setSource(e.target.value)}>
                    <option value="">{t('Оба сразу')}</option>
                    <option value="modrinth">{t('Сначала Modrinth')}</option>
                    <option value="curseforge">{t('Сначала CurseForge')}</option>
                  </select>
                </div>
              </div>
              <div className="ai-row" style={{ gridTemplateColumns: '1fr' }}>
                <div>
                  <label className="l" htmlFor={field + '-model'}>{t('Модель ИИ')}</label>
                  <select
                    id={field + '-model'} value={cfgModel}
                    onChange={(e) => {
                      const v = e.target.value;
                      const cfg = useStore.getState().config;
                      useStore.getState().setConfig({ ...cfg, aiPackModel: v });
                    }}
                  >
                    <option value="">
                      {cfgProvider === 'opencode' ? t('Первая доступная') : t('По умолчанию')}
                    </option>
                    {cfgModel && !models.includes(cfgModel) && <option value={cfgModel}>{cfgModel}</option>}
                    {models.map((m) => (
                      <option key={m} value={m}>
                        {m}
                      </option>
                    ))}
                  </select>
                </div>
              </div>
              <div className="hint" style={{ marginBottom: 4 }}>
                {t('Пусто в лимите — модов будет сколько нужно сборке. «Оба сразу» ищет в двух каталогах, приоритетный — сначала в нём, а если там пусто, то в другом. Модель — кто именно собирает сборку.')}
              </div>

              {err && <div className="ai-err">{err}</div>}

              <div className="row g8" style={{ justifyContent: 'flex-end', marginTop: 18 }}>
                <button type="button" className="btn" onClick={dismiss} disabled={busy}>
                  {t('Назад')}
                </button>
                <button type="button" className="btn pr" onClick={() => void makePlan()} disabled={busy}>
                  {busy ? t('Подбираю сборку…') : t('Составить сборку')}
                </button>
              </div>
            </>
          )}

          {phase === 'plan' && plan && (
            <>
              <h2 id={field + '-title'}>{t('План сборки')}</h2>

              <label className="l" htmlFor={field + '-name'}>{t('Название')}</label>
              <input id={field + '-name'} data-dialog-initial type="text" value={name} onChange={(e) => setName(e.target.value)} />

              <div className="ai-meta">
                <span className="inst-tag">{LOADER_LABEL[plan.loader as Loader] ?? plan.loader}</span>
                <span className="inst-tag">{plan.mcVersion}</span>
                <span className="hint">{t('модель: {m}', { m: plan.model })}</span>
              </div>

              <label className="l" htmlFor={field + '-description'}>{t('Описание')}</label>
              <textarea id={field + '-description'} rows={3} value={desc} onChange={(e) => setDesc(e.target.value)} />

              <div className="ai-list-wrap">
                <div className="ai-sec">{t('Моды: {n}', { n: plan.mods.length })}</div>
                <div className="ai-list">{plan.mods.map(row)}</div>

                {plan.resourcepacks.length > 0 && (
                  <>
                    <div className="ai-sec">{t('Ресурс-паки: {n}', { n: plan.resourcepacks.length })}</div>
                    <div className="ai-list">{plan.resourcepacks.map(row)}</div>
                  </>
                )}

                {plan.shaders.length > 0 && (
                  <>
                    <div className="ai-sec">{t('Шейдеры: {n}', { n: plan.shaders.length })}</div>
                    <div className="ai-list">{plan.shaders.map(row)}</div>
                  </>
                )}
              </div>

              {plan.skipped.length > 0 && (
                <div className="hint" style={{ marginTop: 8 }}>
                  {t('Не нашлись в каталоге: {list}', { list: plan.skipped.join(', ') })}
                </div>
              )}

              {err && <div className="ai-err">{err}</div>}

              <div className="row g8" style={{ justifyContent: 'flex-end', marginTop: 18 }}>
                <button type="button" className="btn" onClick={() => setPhase('form')}>
                  {t('Назад')}
                </button>
                <button
                  type="button"
                  className="btn pr"
                  disabled={chosen.length === 0}
                  onClick={() => void build()}
                >
                  {t('Создать профиль и поставить {n}', { n: chosen.length })}
                </button>
              </div>
            </>
          )}

          {phase === 'incomplete' && target && (
            <>
              <h2 id={field + '-title'}>{t('Сборка не завершена')}</h2>
              <p>{t('Профиль: {name}', { name })} · {t('Установлено: {n} из {total}', { n: done, total })}</p>
              {fails.length > 0 && <ul className="ai-err" role="alert">{fails.map((f, index) => <li key={index}>{f}</li>)}</ul>}
              {err && <p className="ai-err" role="alert">{err}</p>}
              <div className="row g8" style={{ justifyContent: 'flex-end' }}>
                <button type="button" className="btn" data-dialog-initial onClick={() => openTarget(target)}>{t('Открыть профиль')}</button>
                <button type="button" className="btn pr" onClick={() => void build()}>{t('Повторить')}</button>
              </div>
            </>
          )}

          {phase === 'build' && (
            <>
              <h2 id={field + '-title'}>{t('Ставлю сборку…')}</h2>
              <div className="ai-bar">
                <span style={{ width: pct + '%' }} />
              </div>
              <div className="hint" style={{ marginTop: 8 }}>
                {done} / {total}
                {cur ? ' · ' + cur : ''}
              </div>
              {fails.length > 0 && (
                <div className="ai-err" style={{ marginTop: 12 }}>
                  {t('Не установились:')} {fails.join('; ')}
                </div>
              )}
            </>
          )}
        </div>
      </div>
    </div>
  );
}
