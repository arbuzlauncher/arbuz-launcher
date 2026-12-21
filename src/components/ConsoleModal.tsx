// Оверлей с консолью запущенной игры (стили .ov, .mod.wide, .con-h).
//
// Умная консоль (Б2): фильтры INFO/WARN/ERROR, поиск, подсветка ошибок,
// копирование выбранного/всего. Клик по строке стектрейса показывает,
// какому модулю принадлежит класс (индекс классов из jar-ов mods/).
import { useEffect, useMemo, useRef, useState } from 'react';
import { api } from '../lib/api';
import { useDialogFocus } from '../lib/dialog-focus';
import { gameLogLevel } from '../lib/game-log';
import { isRunning } from '../lib/launch';
import { MonitorPanel } from './GameMonitor';
import { useT } from '../lib/i18n';
import { useStore } from '../store';

/** Стабильная ссылка: селектор не должен возвращать новый массив на каждый вызов. */
const EMPTY_LINES: string[] = [];

type Level = 'all' | 'info' | 'warn' | 'error';

/** Класс из строки стектрейса `at com.example.Foo.bar(Foo.java:1)`. */
function classOf(line: string): string | null {
  // The capture ends before the method. Java 9+ can prefix a frame with
  // a module or class-loader name (for example app//com.example.Foo.run).
  return /\bat\s+(?:[^\s(]*\/)?([\p{L}\p{M}\p{N}.$_]+)\.[\p{L}\p{M}\p{N}$_<>]+\(/u.exec(line)?.[1] ?? null;
}

export function ConsoleModal() {
  const id = useStore((s) => s.console);
  const session = useStore(s => id ? s.launchSessions[id] : undefined);
  return id === null ? null : <GameConsole key={JSON.stringify([id, session ?? null])} id={id} />;
}

function GameConsole({ id }: { id: string }) {
  const lines = useStore(s => s.logs[id] ?? EMPTY_LINES);
  const live = useStore(s => s.live[id] === true);
  const active = useStore(s => isRunning(s, id));
  const t = useT();
  const ref = useRef<HTMLPreElement>(null);
  const dialog = useRef<HTMLDivElement>(null);
  const close = () => useStore.getState().set({ console: null });
  useDialogFocus(dialog, true, close, '.bottom-play:not([disabled])');
  const [level, setLevel] = useState<Level>('all');
  const [search, setSearch] = useState('');
  const [owner, setOwner] = useState<{ cls: string; text: string } | null>(null);
  const ownerRequest = useRef(0);
  const dismissOwner = () => {
    ownerRequest.current++;
    setOwner(null);
  };
  useEffect(() => () => { ownerRequest.current++; }, []);
  const [fileLines, setFileLines] = useState<string[]>([]);
  const [loading, setLoading] = useState(false);

  // После перезапуска лаунчера живых строк нет — показываем latest.log.
  const loadFile = () => {
    if (isRunning(useStore.getState(), id)) return;
    setLoading(true);
    void api
      .readGameLog(id)
      .then(setFileLines)
      .catch((e) => useStore.getState().toastMsg(String(e)))
      .finally(() => setLoading(false));
  };

  useEffect(() => {
    setFileLines([]);
    setOwner(null);
    if (!id) return;
    if ((useStore.getState().logs[id]?.length ?? 0) === 0) loadFile();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [id]);

  // Игра ещё пишет в файл, а живого потока нет (запуск не из лаунчера) —
  // подтягиваем хвост, чтобы консоль не стояла на месте.
  useEffect(() => {
    if (!id || live || lines.length > 0) return;
    const timer = window.setInterval(loadFile, 4000);
    return () => window.clearInterval(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [id, live, lines.length]);

  const all = active || lines.length > 0 ? lines : fileLines;

  // Автопрокрутка вниз при появлении новых строк.
  useEffect(() => {
    const el = ref.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [all]);

  const shown = useMemo(() => {
    const q = search.trim().toLowerCase();
    return all.filter((l) => {
      if (level !== 'all' && gameLogLevel(l) !== level) return false;
      if (q && !l.toLowerCase().includes(q)) return false;
      return true;
    });
  }, [all, level, search]);

  const counts = useMemo(() => {
    let warn = 0;
    let error = 0;
    for (const l of all) {
      const lv = gameLogLevel(l);
      if (lv === 'warn') warn += 1;
      else if (lv === 'error') error += 1;
    }
    return { warn, error };
  }, [all]);

  const copyAll = () => {
    void navigator.clipboard
      .writeText(shown.join('\n'))
      .then(() => useStore.getState().toastMsg(t('Скопировано')))
      .catch((e) => useStore.getState().toastMsg(String(e)));
  };

  const copySelection = () => {
    const sel = document.getSelection()?.toString() ?? '';
    if (!sel) {
      useStore.getState().toastMsg(t('Сначала выделите строки'));
      return;
    }
    void navigator.clipboard
      .writeText(sel)
      .then(() => useStore.getState().toastMsg(t('Скопировано')))
      .catch((e) => useStore.getState().toastMsg(String(e)));
  };

  const inspectClass = (cls: string) => {
    const request = ++ownerRequest.current;
    setOwner({ cls, text: t('Ищу, какому модулю принадлежит класс…') });
    void api
      .findClassOwner(id, cls)
      .then((o) => {
        if (request !== ownerRequest.current) return;
        setOwner({
          cls,
          text: o
            ? t('Класс из мода: {name} ({file})', { name: o.name, file: o.file })
            : t('Класс не найден в mods/ — это класс игры или общей библиотеки'),
        });
      })
      .catch((e) => {
        if (request === ownerRequest.current) setOwner({ cls, text: String(e) });
      });
  };

  return (
    <div
      className="ov game-console-overlay"
      onClick={e => { if (e.target === e.currentTarget) close(); }}
    >
      <div className="mod wide game-console" ref={dialog} tabIndex={-1}
        role="dialog" aria-modal="true" aria-labelledby="game-console-title">
        <div className="r">
          <div className="con-h">
            <b id="game-console-title" style={{ flex: 1, fontWeight: 600 }}>{t('Консоль игры')}</b>
            <span className="hint" style={{ marginRight: 4 }}>
              {live ? t('в реальном времени') : lines.length > 0 ? t('Лог прошлого запуска') : fileLines.length > 0 ? t('из latest.log') : ''}
            </span>
            <span className="hint" style={{ marginRight: 10 }}>
              {counts.error > 0 && (
                <span style={{ color: 'var(--err, #d9503f)', marginRight: 8 }}>
                  {t('ошибок: {n}', { n: counts.error })}
                </span>
              )}
              {counts.warn > 0 && (
                <span style={{ color: 'var(--warn, #d9a63a)' }}>
                  {t('предупреждений: {n}', { n: counts.warn })}
                </span>
              )}
            </span>
            <button className="btn sm" onClick={close}>
              {t('Закрыть')}
            </button>
          </div>
          <div className="con-h con-tools">
            <div className="seg" style={{ marginRight: 2 }}>
              {(['all', 'info', 'warn', 'error'] as Level[]).map((lv) => (
                <button
                  key={lv}
                  type="button"
                  className={level === lv ? 'on' : ''}
                  onClick={() => setLevel(lv)}
                >
                  {t(lv === 'all' ? 'Все' : lv === 'info' ? 'Инфо' : lv === 'warn' ? 'Предупр.' : 'Ошибки')}
                </button>
              ))}
            </div>
            <input
              type="text"
              data-dialog-initial
              aria-label={t('Поиск по логу')}
              placeholder={t('Поиск…')}
              value={search}
              onChange={(e) => setSearch(e.target.value)}
            />
            <button className="btn sm" onClick={loadFile} disabled={active || loading} title={t('Перечитать latest.log')}>
              {loading ? '…' : t('Обновить')}
            </button>
            <button
              className="btn sm"
              onClick={() => {
                if (!id) return;
                void api.openLogsFolder(id).catch((e) => useStore.getState().toastMsg(String(e)));
              }}
            >
              {t('Папка логов')}
            </button>
            <button className="btn sm" onClick={copySelection}>
              {t('Копировать выбранное')}
            </button>
            <button className="btn sm" onClick={copyAll}>
              {t('Копировать всё')}
            </button>
          </div>
          <MonitorPanel id={id} />
          {owner && (
            <div className="row" style={{ padding: '6px 14px', background: 'var(--s1, #212225)' }}>
              <span className="hint" style={{ fontFamily: 'ui-monospace,monospace' }}>{owner.cls}</span>
              <span className="hint" style={{ marginLeft: 10 }}>
                {owner.text}
              </span>
              <span style={{ flex: 1 }} />
              <button className="btn sm" aria-label={t('Закрыть сведения о классе')} onClick={dismissOwner}>
                ×
              </button>
            </div>
          )}
          <pre ref={ref}>
            {shown.length === 0 && (
              <div className="hint" style={{ padding: '8px 0' }}>
                {loading
                  ? t('Читаю лог…')
                  : all.length === 0
                    ? t('Логов пока нет — запустите игру')
                    : t('Ничего не найдено')}
              </div>
            )}
            {shown.map((l, i) => {
              const lv = gameLogLevel(l);
              const cls = classOf(l);
              return (
                <div
                  key={i}
                  className={'con-line' + (cls ? ' con-frame' : '')}
                  style={{
                    color:
                      lv === 'error'
                        ? 'var(--err, #d9503f)'
                        : lv === 'warn'
                          ? 'var(--warn, #d9a63a)'
                          : undefined,
                    cursor: cls ? 'pointer' : undefined,
                    minHeight: '1em',
                  }}
                  onClick={cls ? () => inspectClass(cls) : undefined}
                >
                  {l || ' '}
                </div>
              );
            })}
          </pre>
        </div>
      </div>
    </div>
  );
}
