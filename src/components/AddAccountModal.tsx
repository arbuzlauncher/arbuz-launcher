// Модалка добавления аккаунта (.mod из макета, функция modal())
import { useCallback, useEffect, useLayoutEffect, useRef, useState, type MouseEvent, type ReactNode } from 'react';
import { openUrl } from '@tauri-apps/plugin-opener';
import { api, type DeviceCode } from '../lib/api';
import { refreshSavedAccounts, selectAccount } from '../lib/accountSelection';
import { useDialogFocus } from '../lib/dialog-focus';
import { onMsStep, onPluginEvent } from '../lib/events';
import { useT } from '../lib/i18n';
import { useStore } from '../store';

type Kind = 'ms' | 'ely' | 'off' | 'lsk';
type ModalKind = Kind | 'pick' | 'plug';

interface AuthProvider {
  id: string;
  name: string;
  description?: string;
  plugin: string;
  hint?: string;
  fields?: { key: string; label?: string; type?: string; placeholder?: string }[];
}

const KINDS: [Kind, string][] = [
  ['ms', 'Microsoft'],
  ['ely', 'Ely.by'],
  ['lsk', 'LittleSkin'],
  ['off', 'Offline-аккаунт'],
];

/** Короткое пояснение к каждому способу входа. */
const HINTS: Record<Kind, string> = {
  ms: 'Вход по коду в браузере. Нужен аккаунт Microsoft с Minecraft.',
  ely: 'Аккаунт Ely.by — логин и пароль.',
  lsk: 'Аккаунт LittleSkin — логин и пароль.',
  off: 'Без аккаунта: введите ник и играйте. Серверы доступны, но скина не будет.',
};

const KIND_ICON: Record<Kind, ReactNode> = {
  ms: (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <rect x="3" y="3" width="8" height="8" />
      <rect x="13" y="3" width="8" height="8" />
      <rect x="3" y="13" width="8" height="8" />
      <rect x="13" y="13" width="8" height="8" />
    </svg>
  ),
  ely: (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <path d="M12 3 4 6v6c0 4.5 3.4 7.6 8 9 4.6-1.4 8-4.5 8-9V6l-8-3Z" />
      <path d="m9 12 2 2 4-4" />
    </svg>
  ),
  lsk: (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <path d="M4 7h7v7H4zM13 7h7v7h-7zM4 16h7v4H4zM13 16h7v4h-7z" />
    </svg>
  ),
  off: (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <circle cx="12" cy="8" r="4" />
      <path d="M4 21c0-4.4 3.6-7 8-7s8 2.6 8 7" />
    </svg>
  ),
};

/** Ссылка, на которой Microsoft подставляет код сам. */
const linkOf = (d: DeviceCode): string =>
  d.verification_url || `${d.verification_uri}?otc=${encodeURIComponent(d.user_code)}`;

const shortLink = (url: string): string => url.replace(/^https?:\/\//, '').replace(/\?.*$/, '');

function newAttemptId(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  bytes[6] = (bytes[6] & 15) | 64;
  bytes[8] = (bytes[8] & 63) | 128;
  return Array.from(bytes, (b, i) => (i === 4 || i === 6 || i === 8 || i === 10 ? '-' : '') + b.toString(16).padStart(2, '0')).join('');
}

export function AddAccountModal() {
  const modal = useStore((s) => s.modal);
  const t = useT();
  const dialog = useRef<HTMLDivElement>(null);
  const lastPicked = useRef('');
  const close = useCallback(() => useStore.getState().set({ modal: null }), []);
  const page = modal?.p === 'plug' ? 'plug:' + modal.provider + ':' + modal.owner : modal?.p;
  useDialogFocus(dialog, !!modal, close, '#account-menu-trigger');
  useLayoutEffect(() => {
    if (!page) {
      lastPicked.current = '';
      return;
    }
    const root = dialog.current;
    const target = root?.querySelector<HTMLElement>('[data-dialog-initial]')
      ?? root?.querySelector<HTMLElement>('.acc-card')
      ?? root;
    target?.focus({ preventScroll: true });
  }, [page]);
  if (!modal) return null;
  const choose = (next: NonNullable<typeof modal>, item: string) => {
    lastPicked.current = item;
    useStore.getState().set({ modal: next });
  };
  return (
    <div className="ov" onClick={(event: MouseEvent<HTMLDivElement>) => {
      if (event.target === event.currentTarget) close();
    }}>
      <div className="mod acc-mod" ref={dialog} tabIndex={-1} role="dialog" aria-modal="true" aria-label={t('Добавить аккаунт')}>
        <div className="r">
          <div className="row g8" style={{ alignItems: 'flex-start' }}>
            {modal.p !== 'pick' && (
              <button
                type="button"
                className="acc-back"
                onClick={() => {
                  lastPicked.current = modal.p === 'plug' ? 'plug:' + modal.provider : modal.p;
                  useStore.getState().set({ modal: { p: 'pick' } });
                }}
              >
                ← {t('Назад')}
              </button>
            )}
            <button type="button" className="btn sm" style={{ marginInlineStart: 'auto' }} onClick={close}>
              {t('Закрыть')}
            </button>
          </div>
          <AccountForm key={page} picker={lastPicked.current} choose={choose} />
        </div>
      </div>
    </div>
  );
}

function AccountForm({ picker, choose }: {
  picker: string;
  choose: (modal: NonNullable<ReturnType<typeof useStore.getState>['modal']>, item: string) => void;
}) {
  const modal = useStore((s) => s.modal);
  const mounted = useRef(true);
  useLayoutEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  const t = useT();
  const localized = useRef(t);
  useLayoutEffect(() => { localized.current = t; }, [t]);
  const [name, setName] = useState('');
  const [login, setLogin] = useState('');
  const [password, setPassword] = useState('');
  const [characters, setCharacters] = useState<{id:string; name:string}[]>([]);
  const [dc, setDc] = useState<DeviceCode | null>(null);
  const [err, setErr] = useState('');
  const [step, setStep] = useState('');
  const [busy, setBusy] = useState(false);
  const [providers, setProviders] = useState<AuthProvider[]>([]);
  const [providerStatus, setProviderStatus] = useState<'loading' | 'ready' | 'error'>('loading');
  const [providerRefresh, retryProviders] = useState(0);
  const [cred, setCred] = useState<Record<string, string>>({});
  const [savedId, setSavedId] = useState<string | null>(null);
  const completionFocus = useRef<HTMLButtonElement>(null);
  useLayoutEffect(() => {
    if (savedId && !busy) completionFocus.current?.focus({ preventScroll: true });
  }, [savedId, busy]);

  // Every modal generation owns its own IPC lease and event stream.
  const msAttempt = useRef<string | null>(null);
  const msCleanup = useRef<Promise<void>>(Promise.resolve());

  const kind: ModalKind | null = modal?.p ?? null;
  const providerId = modal?.p === 'plug' ? modal.provider : '';
  const candidate = providers.find((p) => p.id === providerId);
  // A replacement registration with the same public name is not the former recipient.
  const owner = modal?.p === 'plug' ? modal.owner : undefined;
  useLayoutEffect(() => {
    if (kind !== 'plug' || savedId) return;
    if (!candidate) {
      // A transient read cannot prove removal. An authoritative empty reply can.
      if (providerStatus === 'ready') setCred({});
      return;
    }
    if (owner !== candidate.plugin) {
      setCred({});
      useStore.getState().set({ modal: { p: 'pick' } });
    }
  }, [candidate, kind, owner, providerStatus, savedId]);
  const provider = owner === candidate?.plugin ? candidate : undefined;

  useEffect(() => {
    let live = true;
    let generation = 0;
    let unlisten: (() => void) | undefined;
    const refresh = () => {
      const current = ++generation;
      setProviderStatus('loading');
      void api.pluginAuthProviders().then(list => {
        if (!live || current !== generation) return;
        setProviders(list as unknown as AuthProvider[]);
        setProviderStatus('ready');
      }).catch(() => {
        if (live && current === generation) setProviderStatus('error');
      });
    };
    void onPluginEvent(p => {
      if (p.event === 'plugins.changed' || p.event === 'auth.registered') refresh();
    }).then(un => { if (!live) un(); else { unlisten = un; refresh(); } }).catch(() => {});
    refresh();
    return () => { live = false; unlisten?.(); };
  }, [providerRefresh]);

  // Provider authentication has already committed the account. A failed
  // follow-up read or selection must never send credentials to the provider again.
  const done = useCallback(async (id: string, accepts: () => boolean = () => true) => {
    const current = () => mounted.current && useStore.getState().modal === modal && accepts();
    if (current()) {
      setSavedId(id);
      setErr('');
      setPassword('');
      setCred({});
    }
    try {
      // Also refresh a newly saved account if the user closed the old modal,
      // but never let that old operation select it or close a newer modal.
      await refreshSavedAccounts();
      if (!current()) return;
      if (!await selectAccount(id, current)) {
        if (current()) setErr(localized.current('Не удалось выбрать сохранённый аккаунт'));
        return;
      }
      const st = useStore.getState();
      st.set({ modal: null, menu: false });
      st.toastMsg(localized.current('Аккаунт добавлен'));
    } catch (error) {
      if (current()) setErr(String(error));
    }
  }, [modal]);
  const retrySaved = async () => {
    if (!savedId || busy) return;
    setBusy(true);
    try {
      await done(savedId);
    } finally {
      if (mounted.current) setBusy(false);
    }
  };

  // Этапы входа приходят с бэкенда, чтобы пользователь видел, где именно
  // процесс остановился, а не просто «ничего не произошло».
  useEffect(() => {
    let un: (() => void) | null = null;
    let dead = false;
    void onMsStep((p) => {
      if (!dead && p.attemptId === msAttempt.current) setStep(localized.current(p.text));
    }).then((f) => {
      if (dead) f();
      else un = f;
    });
    return () => {
      dead = true;
      un?.();
    };
  }, []);

  const stopMs = useCallback(() => {
    const id = msAttempt.current;
    msAttempt.current = null;
    if (id) {
      // Serialize cancellation ahead of the next new lease.
      msCleanup.current = msCleanup.current.then(() => api.msCancel(id)).catch(() => {});
    }
  }, []);

  const openMs = useCallback(async (code: DeviceCode, id: string) => {
    try {
      await openUrl(linkOf(code));
    } catch {
      if (msAttempt.current === id) {
        setStep(localized.current('Откройте ссылку ниже в браузере и подтвердите вход'));
      }
    }
  }, []);

  const startMs = useCallback(async () => {
    stopMs();
    const id = newAttemptId();
    msAttempt.current = id;
    setDc(null);
    setErr('');
    setStep('');
    setBusy(true);
    const accepts = () => msAttempt.current === id && useStore.getState().modal?.p === 'ms';
    try {
      await msCleanup.current;
      if (!accepts()) return;
      const code = await api.msBegin(id);
      if (!accepts()) return;
      setDc(code);
      setStep(localized.current('Ожидание подтверждения в браузере'));
      void openMs(code, id);
      const account = await api.msPoll(id);
      await done(account.id, accepts);
    } catch (e) {
      if (!accepts()) return;
      setErr(String(e));
      setStep('');
      setDc(null);
    } finally {
      if (accepts()) setBusy(false);
    }
  }, [done, openMs, stopMs]);

  useEffect(() => {
    if (kind !== 'ms') { setBusy(false); return; }
    void startMs();
    return stopMs;
  }, [kind, startMs, stopMs]);

  if (kind === null) return null;

  const addOffline = async () => {
    const nick = name.trim();
    if (!nick) {
      useStore.getState().toastMsg(t('Введите никнейм'));
      return;
    }
    if (busy) return;
    setBusy(true);
    try {
      const acc = await api.offlineAdd(nick);
      // Ник однозначно задаёт UUID, поэтому берём список с бэкэнда:
      // повторное добавление того же ника не создаёт дубликат в интерфейсе.
      await done(acc.id);
    } catch (e) {
      if (mounted.current) useStore.getState().toastMsg(String(e));
    } finally {
      if (mounted.current) setBusy(false);
    }
  };

  const addPass = async (k: 'ely' | 'lsk', selected: string | null = null) => {
    if (busy) return;
    if (!login.trim() || !password) {
      useStore.getState().toastMsg(t('Введите логин и пароль'));
      return;
    }
    setBusy(true);
    try {
      const acc = k === 'ely' ? await api.elybyLogin(login.trim(), password) : await api.littleLogin(login.trim(), password, selected);
      if ('profiles' in acc) { if (mounted.current) setCharacters(acc.profiles); return; }
      await done(acc.id);
    } catch (e) {
      if (mounted.current) useStore.getState().toastMsg(String(e));
    } finally {
      if (mounted.current) setBusy(false);
    }
  };

  const addPlugin = async () => {
    if (!provider || busy) return;
    setBusy(true);
    try {
      const acc = await api.pluginAuthLogin(provider.id, cred, provider.plugin);
      await done(acc.id);
    } catch (e) {
      if (mounted.current) useStore.getState().toastMsg(String(e));
    } finally {
      if (mounted.current) setBusy(false);
    }
  };

  const msReopen = () => {
    if (dc && msAttempt.current) void openMs(dc, msAttempt.current);
  };

  let form = null;
  if (savedId) {
    form = (
      <>
        <h2>{t('Аккаунт сохранён')}</h2>
        <p className="hint">{busy ? t('Выбираем сохранённый аккаунт…') : t('Повторно входить не нужно.')}</p>
        {err && <p className="hint" role="alert">{err}</p>}
        <button ref={completionFocus} className="btn pr" disabled={busy} onClick={() => void retrySaved()}>
          {t('Повторить выбор аккаунта')}
        </button>
      </>
    );
  } else if (kind === 'pick') {
    form = (
      <>
        <h2>{t('Добавить аккаунт')}</h2>
        <p className="hint" style={{ marginBottom: 16 }}>
          {t('Выберите, как войти в игру')}
        </p>
        {providerStatus === 'loading' && <p className="hint" role="status">{t('Проверяю…')}</p>}
        {providerStatus === 'error' && (
          <div className="row g8" style={{ flexWrap: 'wrap', marginBottom: 8 }}>
            <span className="hint" role="alert">{t('Не удалось прочитать список способов входа')}</span>
            <button type="button" className="btn sm" onClick={() => retryProviders(value => value + 1)}>
              {t('Повторить проверку')}
            </button>
          </div>
        )}
        <div className="acc-pick">
          {KINDS.map(([k, label]) => (
            <button
              key={k}
              type="button"
              className="acc-card"
              data-dialog-initial={picker === k || (!picker && k === KINDS[0][0]) ? '' : undefined}
              onClick={() => choose({ p: k }, k)}
            >
              <span className={'acc-ic ' + k}>{KIND_ICON[k]}</span>
              <span className="acc-tx">
                <b>{t(label)}</b>
                <span className="hint">{t(HINTS[k])}</span>
              </span>
              <span className="acc-go">→</span>
            </button>
          ))}
          {providers.map((p) => (
            <button
              key={p.id}
              type="button"
              className="acc-card"
              data-dialog-initial={picker === 'plug:' + p.id ? '' : undefined}
              onClick={() => choose({ p: 'plug', provider: p.id, owner: p.plugin }, 'plug:' + p.id)}
            >
              <span className="acc-ic off">🔌</span>
              <span className="acc-tx">
                <b>{p.name}</b>
                <span className="hint">{p.description || t('Способ входа от плагина')}</span>
              </span>
              <span className="acc-go">→</span>
            </button>
          ))}
        </div>
      </>
    );
  } else if (kind === 'ms') {
    form = (
      <>
        <h2 tabIndex={-1} data-dialog-initial>{t('Вход через Microsoft')}</h2>
        <p className="hint" style={{ marginBottom: 14 }}>
          {t('Страница входа откроется в браузере, код подставится сам. Лаунчер получит токены Xbox и Minecraft.')}
        </p>
        {!dc ? (
          <div className="panel" style={{ padding: 14, background: 'var(--s2)' }}>
            <b style={{ fontWeight: 500 }}>{err ? t('Вход недоступен') : t('Получаем код устройства…')}</b>
            {err && <p className="hint" style={{ marginTop: 6 }} role="alert">{err}</p>}
            {err && <button className="btn pr" disabled={busy} onClick={() => void startMs()}>
              {t('Попробовать снова')}
            </button>}
          </div>
        ) : (
          <>
            <div className="panel" style={{ padding: 16, textAlign: 'center', background: 'var(--s2)' }}>
              <div className="hint">{t('Код устройства')}</div>
              <b style={{ fontSize: 28, letterSpacing: '.18em', fontWeight: 600 }}>
                {dc.user_code}
              </b>
              <div className="hint">{shortLink(linkOf(dc))}</div>
            </div>
            <p className="hint" style={{ marginTop: 10, minHeight: 16 }}>
              {step || t('Код уже подставлен — подтвердите вход в браузере')}
            </p>
            {err && (
              <p className="hint" style={{ marginTop: 10, color: 'var(--err, #d9503f)' }}>
                {err}
              </p>
            )}
            <div className="row g8" style={{ marginTop: 16 }}>
              <button className="btn pr" onClick={msReopen}>
                {t('Открыть браузер')}
              </button>
            </div>
          </>
        )}
      </>
    );
  } else if (kind === 'lsk' && characters.length > 0) {
    form = <><h2>{t('Выберите персонажа LittleSkin')}</h2>
      {characters.map((p, index) => <button key={p.id} className="btn" data-dialog-initial={index === 0 ? '' : undefined} disabled={busy} onClick={() => void addPass('lsk', p.id)}>{p.name}</button>)}
    </>;
  } else if (kind === 'ely' || kind === 'lsk') {
    form = (
      <>
        <h2>{t(kind === 'ely' ? 'Вход через Ely.by' : 'Вход через LittleSkin')}</h2>
        <label className="l">{t('Логин или e-mail')}</label>
        <input
          type="text"
          data-dialog-initial
          value={login}
          onChange={(e) => setLogin(e.target.value)}
          placeholder="Steve"
        />
        <label className="l">{t('Пароль')}</label>
        <input
          type="password"
          value={password}
          onChange={(e) => setPassword(e.target.value)}
          placeholder="••••••••"
        />
        <div className="sw">
          <div>
            <b style={{ fontWeight: 500 }}>authlib-injector</b>
            <div className="hint">{t('Подключается автоматически при запуске')}</div>
          </div>
          <div className="tg on" />
        </div>
        <button className="btn pr" disabled={busy} onClick={() => void addPass(kind)}>
          {t('Войти')}
        </button>
      </>
    );
  } else if (kind === 'plug' && !provider) {
    form = (
      <>
        <h2>{t('Вход через плагин')}</h2>
        {providerStatus === 'loading' ? (
          <p className="hint" role="status">{t('Проверяю…')}</p>
        ) : (
          <>
            <p className="hint" role="alert">
              {t(providerStatus === 'error'
                ? 'Не удалось прочитать список способов входа'
                : 'Этот способ входа больше недоступен. Выберите другой или повторите проверку.')}
            </p>
            <button type="button" className="btn sm" onClick={() => retryProviders(value => value + 1)}>
              {t('Повторить проверку')}
            </button>
          </>
        )}
      </>
    );
  } else if (kind === 'plug') {
    const fields = provider?.fields?.length
      ? provider.fields
      : [
          { key: 'login', label: t('Логин или e-mail'), type: 'text', placeholder: 'Steve' },
          { key: 'password', label: t('Пароль'), type: 'password', placeholder: '••••••••' },
        ];
    form = (
      <>
        <h2>{provider?.name || t('Вход через плагин')}</h2>
        <p className="hint" style={{ marginBottom: 14 }}>
          {provider?.hint || provider?.description || t('Этот способ входа добавлен плагином.')}
        </p>
        {fields.map((f, index) => (
          <div key={f.key}>
            <label className="l">{f.label || f.key}</label>
            <input
              type={f.type || 'text'}
              data-dialog-initial={index === 0 ? '' : undefined}
              value={cred[f.key] ?? ''}
              placeholder={f.placeholder}
              onChange={(e) => setCred((c) => ({ ...c, [f.key]: e.target.value }))}
            />
          </div>
        ))}
        <button className="btn pr" disabled={busy || !provider} onClick={() => void addPlugin()}>
          {busy ? t('Входим…') : t('Войти')}
        </button>
        {provider?.plugin && (
          <p className="hint" style={{ marginTop: 10 }}>
            {t('Провайдер плагина: {p}', { p: provider.plugin })}
          </p>
        )}
      </>
    );
  } else {
    form = (
      <>
        <h2>{t('Offline-аккаунт')}</h2>
        <label className="l">{t('Никнейм')}</label>
        <input
          type="text"
          data-dialog-initial
          maxLength={16}
          placeholder="Steve"
          value={name}
          onChange={(e) => setName(e.target.value)}
        />
        <p className="hint" style={{ margin: '8px 0 16px' }}>
          {t('От 3 до 16 символов. Аккаунт не нужен: можно играть на серверах, но скина не будет.')}
        </p>
        <button className="btn pr" disabled={busy} onClick={() => void addOffline()}>
          {t('Добавить')}
        </button>
      </>
    );
  }

  return form;
}
