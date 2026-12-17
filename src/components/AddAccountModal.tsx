// Модалка добавления аккаунта (.mod из макета, функция modal())
import { useCallback, useEffect, useRef, useState, type MouseEvent, type ReactNode } from 'react';
import { openUrl } from '@tauri-apps/plugin-opener';
import { api, type DeviceCode } from '../lib/api';
import { onMsStep } from '../lib/events';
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
  const [name, setName] = useState('');
  const [login, setLogin] = useState('');
  const [password, setPassword] = useState('');
  const [dc, setDc] = useState<DeviceCode | null>(null);
  const [err, setErr] = useState('');
  const [step, setStep] = useState('');
  const [busy, setBusy] = useState(false);
  const [providers, setProviders] = useState<AuthProvider[]>([]);
  const [cred, setCred] = useState<Record<string, string>>({});

  // Every modal generation owns its own IPC lease and event stream.
  const msAttempt = useRef<string | null>(null);
  const msCleanup = useRef<Promise<void>>(Promise.resolve());

  const kind: ModalKind | null = modal?.p ?? null;
  const providerId = modal?.p === 'plug' ? modal.provider : '';
  const provider = providers.find((p) => p.id === providerId);

  useEffect(() => {
    void api
      .pluginAuthProviders()
      .then((list) => setProviders(list as unknown as AuthProvider[]))
      .catch(() => {});
  }, []);

  /** Общий финал успешного входа: список аккаунтов, активный, закрытие. */
  const done = useCallback(async (id: string, accepts: () => boolean = () => true) => {
    const list = await api.listAccounts();
    if (!accepts()) return;
    const st = useStore.getState();
    st.set({
      accounts: list,
      config: { ...st.config, activeAccount: id },
      modal: null,
      menu: false,
    });
    st.toastMsg(t('Аккаунт добавлен'));
    setName('');
    setLogin('');
    setPassword('');
  }, [t]);

  // Этапы входа приходят с бэкенда, чтобы пользователь видел, где именно
  // процесс остановился, а не просто «ничего не произошло».
  useEffect(() => {
    let un: (() => void) | null = null;
    let dead = false;
    void onMsStep((p) => {
      if (!dead && p.attemptId === msAttempt.current) setStep(t(p.text));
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
        setStep(t('Откройте ссылку ниже в браузере и подтвердите вход'));
      }
    }
  }, [t]);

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
      setStep(t('Ожидание подтверждения в браузере'));
      void openMs(code, id);
      const account = await api.msPoll(id);
      if (accepts()) await done(account.id, accepts);
    } catch (e) {
      if (!accepts()) return;
      setErr(String(e));
      setStep('');
      setDc(null);
    } finally {
      if (accepts()) setBusy(false);
    }
  }, [done, openMs, stopMs, t]);

  useEffect(() => {
    if (kind !== 'ms') { setBusy(false); return; }
    void startMs();
    return stopMs;
  }, [kind, startMs, stopMs]);

  const close = useCallback(() => {
    stopMs();
    useStore.getState().set({ modal: null });
    setBusy(false);
    setName('');
    setLogin('');
    setPassword('');
    setCred({});
    setErr('');
    setStep('');
    setDc(null);
  }, [stopMs]);

  useEffect(() => {
    if (!kind) return;
    const escape = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        close();
      }
    };
    document.addEventListener('keydown', escape);
    return () => document.removeEventListener('keydown', escape);
  }, [kind, close]);

  if (kind === null) return null;

  const closeOnBackdrop = (e: MouseEvent<HTMLDivElement>) => {
    if (e.target === e.currentTarget) close();
  };

  const addOffline = async () => {
    const nick = name.trim();
    if (!nick) {
      useStore.getState().toastMsg(t('Введите никнейм'));
      return;
    }
    try {
      const acc = await api.offlineAdd(nick);
      // Ник однозначно задаёт UUID, поэтому берём список с бэкэнда:
      // повторное добавление того же ника не создаёт дубликат в интерфейсе.
      await done(acc.id);
    } catch (e) {
      useStore.getState().toastMsg(String(e));
      try {
        const list = await api.listAccounts();
        useStore.getState().set({ accounts: list });
      } catch (inner) {
        useStore.getState().toastMsg(String(inner));
      }
    }
  };

  const addPass = async (k: 'ely' | 'lsk') => {
    if (!login.trim() || !password) {
      useStore.getState().toastMsg(t('Введите логин и пароль'));
      return;
    }
    setBusy(true);
    try {
      const acc = k === 'ely' ? await api.elybyLogin(login.trim(), password) : await api.littleLogin(login.trim(), password);
      await done(acc.id);
    } catch (e) {
      useStore.getState().toastMsg(String(e));
    } finally {
      setBusy(false);
    }
  };

  const addPlugin = async () => {
    if (!provider) return;
    setBusy(true);
    try {
      const acc = await api.pluginAuthLogin(provider.id, cred);
      await done(acc.id);
    } catch (e) {
      useStore.getState().toastMsg(String(e));
    } finally {
      setBusy(false);
    }
  };

  const msReopen = () => {
    if (dc && msAttempt.current) void openMs(dc, msAttempt.current);
  };

  let form = null;
  if (kind === 'pick') {
    form = (
      <>
        <h2>{t('Добавить аккаунт')}</h2>
        <p className="hint" style={{ marginBottom: 16 }}>
          {t('Выберите, как войти в игру')}
        </p>
        <div className="acc-pick">
          {KINDS.map(([k, label]) => (
            <button
              key={k}
              type="button"
              className="acc-card"
              onClick={() => useStore.getState().set({ modal: { p: k } })}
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
              onClick={() => {
                setCred({});
                useStore.getState().set({ modal: { p: 'plug', provider: p.id } });
              }}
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
        <h2>{t('Вход через Microsoft')}</h2>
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
  } else if (kind === 'ely' || kind === 'lsk') {
    form = (
      <>
        <h2>{t(kind === 'ely' ? 'Вход через Ely.by' : 'Вход через LittleSkin')}</h2>
        <label className="l">{t('Логин или e-mail')}</label>
        <input
          type="text"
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
        {fields.map((f) => (
          <div key={f.key}>
            <label className="l">{f.label || f.key}</label>
            <input
              type={f.type || 'text'}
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
          maxLength={16}
          placeholder="Steve"
          value={name}
          onChange={(e) => setName(e.target.value)}
        />
        <p className="hint" style={{ margin: '8px 0 16px' }}>
          {t('От 3 до 16 символов. Аккаунт не нужен: можно играть на серверах, но скина не будет.')}
        </p>
        <button className="btn pr" onClick={() => void addOffline()}>
          {t('Добавить')}
        </button>
      </>
    );
  }

  return (
    <div className="ov" onClick={closeOnBackdrop}>
      <div className="mod acc-mod" role="dialog" aria-modal="true" aria-label={t('Добавить аккаунт')}>
        <div className="r">
          <div className="row g8" style={{ alignItems: 'flex-start' }}>
            {kind !== 'pick' && (
              <button
                type="button"
                className="acc-back"
                onClick={() => useStore.getState().set({ modal: { p: 'pick' } })}
              >
                ← {t('Назад')}
              </button>
            )}
            <button type="button" className="btn sm" style={{ marginInlineStart: 'auto' }} onClick={close}>
              {t('Закрыть')}
            </button>
          </div>
          {form}
        </div>
      </div>
    </div>
  );
}