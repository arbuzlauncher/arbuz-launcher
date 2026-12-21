// Вкладка «Серверы» в настройках профиля: только чтение servers.dat.
// Серверы добавляются в самой игре — лаунчер их не создаёт и не меняет.
import { useCallback, useEffect, useRef, useState } from 'react';
import { api, type Instance, type PingInfo, type ServerEntry } from '../lib/api';
import { useT } from '../lib/i18n';

/** Параллельных пингов. */
const PING_CONCURRENCY = 6;

function pingColor(ms: number): string | undefined {
  if (ms <= 0) return undefined;
  if (ms < 80) return 'var(--pri)';
  if (ms < 200) return undefined;
  return 'var(--warn, #d9a63a)';
}

export function ServersTab({ inst }: { inst: Instance }) {
  const t = useT();
  const [list, setList] = useState<ServerEntry[] | null>(null);
  const [readError, setReadError] = useState<string | null>(null);
  const [pings, setPings] = useState<Record<string, PingInfo | null>>({});
  const [shown, setShown] = useState(80);
  const completed = useRef(new Set<string>());
  const shownRef = useRef(shown);
  const resumePings = useRef<(() => void) | null>(null);
  const generation = useRef(0);
  const [busy, setBusy] = useState(false);

  const load = useCallback(async () => {
    const mine = ++generation.current;
    setBusy(true);
    setList(null);
    setReadError(null);
    setShown(80);
    completed.current.clear();
    try {
      const servers = await api.serversDatList(inst.id);
      if (mine !== generation.current) return;
      setPings({});
      setList(servers);
    } catch (e) {
      if (mine !== generation.current) return;
      setReadError(String(e));
    } finally {
      if (mine === generation.current) setBusy(false);
    }
  }, [inst.id]);

  useEffect(() => {
    void load();
    return () => { ++generation.current; };
  }, [load]);

  // The list generation owns a single worker. Increasing the visible range
  // extends its queue instead of restarting in-flight requests.
  useEffect(() => {
    if (!list?.length) return;
    let alive = true;
    let working = false;
    const mine = generation.current;
    const current = () => alive && mine === generation.current;
    const run = async () => {
      if (working) return;
      working = true;
      try {
        while (current()) {
          const batch = [...new Set(list.slice(0, shownRef.current).map(sv => sv.ip))]
            .filter(ip => !completed.current.has(ip))
            .slice(0, PING_CONCURRENCY);
          if (!batch.length) break;
          const results = await Promise.all(batch.map(ip => api.serverPing(ip).catch(() => null)));
          if (!current()) break;
          batch.forEach(ip => completed.current.add(ip));
          setPings(prev => {
            const next = { ...prev };
            batch.forEach((ip, index) => { next[ip] = results[index]; });
            return next;
          });
        }
      } finally {
        working = false;
      }
    };
    resumePings.current = () => void run();
    resumePings.current();
    return () => {
      alive = false;
      resumePings.current = null;
    };
  }, [list]);

  useEffect(() => {
    shownRef.current = shown;
    resumePings.current?.();
  }, [shown]);

  return (
    <>
      <div className="row g8" style={{ marginBottom: 12, alignItems: 'center', flexWrap: 'wrap' }}>
        <div className="hint" style={{ flex: 1, minWidth: 220 }}>
          {t('Список берётся из servers.dat профиля. Добавьте серверы в игре — они появятся здесь.')}
        </div>
        <button className="btn sm" disabled={busy} onClick={() => void load()}>
          {busy ? t('Обновляю…') : t('Обновить')}
        </button>
      </div>

      {readError !== null ? (
        <div className="panel" role="alert" style={{ padding: 18 }}>
          <b>{t('Не удалось прочитать список серверов')}</b>
          <div className="hint" style={{ margin: '6px 0' }}>{readError}</div>
          <button className="btn sm" onClick={() => void load()}>{t('Повторить')}</button>
        </div>
      ) : list === null && <div className="hint" role="status">{t('Загрузка…')}</div>}

      {list !== null && list.length === 0 && (
        <div className="panel" style={{ padding: 18 }}>
          <b style={{ fontWeight: 600 }}>{t('Серверов пока нет')}</b>
          <div className="hint" style={{ marginTop: 6 }}>
            {t('Добавьте серверы в игре — они появятся здесь автоматически.')}
          </div>
        </div>
      )}

      {(list ?? []).slice(0, shown).map((sv, i) => {
        const p = pings[sv.ip];
        return (
          <div key={sv.ip + ":" + i} className="panel" style={{ padding: 14, marginBottom: 10 }}>
            <div className="row" style={{ justifyContent: 'space-between', alignItems: 'center' }}>
              <div style={{ minWidth: 0 }}>
                <b style={{ fontWeight: 600 }}>{sv.name || sv.ip}</b>{' '}
                <span className="hint" style={{ fontFamily: 'ui-monospace,monospace' }}>
                  {sv.ip}
                </span>
                <div className="hint">
                  {p?.online
                    ? `${t('онлайн {a}/{b}', { a: p.playersOnline, b: p.playersMax })}${p.version ? ` · ${p.version}` : ''}`
                    : p
                      ? t('не отвечает')
                      : p === null ? t('не удалось проверить') : t('проверяю…')}
                </div>
                {p?.online && p.motd && (
                  <div style={{ fontSize: 12.5, marginTop: 4, opacity: 0.85 }}>{p.motd}</div>
                )}
              </div>
              {p?.online && (
                <span className="lab" style={{ color: pingColor(p.latencyMs), fontWeight: 600, flex: 'none' }}>
                  {p.latencyMs} ms
                </span>
              )}
            </div>
          </div>
        );
      })}
      {list && list.length > shown && <button className="btn sm" onClick={() => setShown(n => n + 80)}>{t('Ещё серверы')}</button>}
    </>
  );
}
