// Настройки профиля → «Консоль»: лог Minecraft этого профиля.
// Пока игра запущена — живые строки, после перезапуска — хвост latest.log.
import { useEffect, useMemo, useRef, useState } from 'react';
import { api, type Instance } from '../lib/api';
import { useT } from '../lib/i18n';
import { gameLogLevel } from '../lib/game-log';
import { LaunchStatus } from './LaunchStatus';
import { isRunning, playInstance } from '../lib/launch';
import { clearGameLog, flushGameLogs, useStore } from '../store';

/** Стабильная ссылка: селектор не должен возвращать новый массив на каждый вызов. */
const EMPTY_LINES: string[] = [];
/** Больше в один экран не рендерим: лог всё равно прокручивается к концу. */
const MAX_SHOWN = 1200;

/** Подсветка: ошибки — красным, предупреждения — жёлтым. */
function lineClass(line: string): string {
  const level = gameLogLevel(line);
  return 'con-line' + (level === 'info' ? '' : level === 'warn' ? ' warn' : ' err');
}

export function ConsoleTab({ inst }: { inst: Instance }) {
  const t = useT();
  const liveLines = useStore((st) => st.logs[inst.id] ?? EMPTY_LINES);
  const previousLines = useStore(st => st.previousLogs[inst.id] ?? EMPTY_LINES);
  const session = useStore(s => s.launchSessions[inst.id]);
  const stopping = useStore(s => s.stopping[inst.id]);
  const live = useStore(s => s.live[inst.id] === true);
  const pct = useStore(s => s.running[inst.id]);
  const running = useStore(s => isRunning(s, inst.id));

  const [q, setQ] = useState('');
  const [follow, setFollow] = useState(true);
  const [fileLog, setFileLog] = useState<{ id: string; session?: number; lines: string[] } | null>(null);
  const [loading, setLoading] = useState(false);
  const ref = useRef<HTMLDivElement>(null);

  const revision = useRef(0);
  const loadFile = () => {
    const request = ++revision.current;
    setLoading(true);
    void api
      .readGameLog(inst.id)
      .then((list) => {
        if (request === revision.current) setFileLog({ id: inst.id, session, lines: list });
      })
      .catch((e) => { if (request === revision.current) useStore.getState().toastMsg(String(e)); })
      .finally(() => { if (request === revision.current) setLoading(false); });
  };

  useEffect(() => { setQ(''); }, [inst.id]);
  useEffect(() => {
    setFileLog(null);
    setLoading(false);
    const st = useStore.getState();
    if (!isRunning(st, inst.id) && !st.logs[inst.id]?.length) loadFile();
    return () => { ++revision.current; };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [inst.id, session, running]);

  // A successful explicit refresh selects the file even when the previous
  // stdout buffer has data. A new run or profile never inherits that file view.
  const currentFile = !running && fileLog?.id === inst.id && fileLog.session === session ? fileLog : null;
  const fromFile = currentFile !== null;
  const lines = currentFile?.lines ?? liveLines;

  const shown = useMemo(() => {
    const needle = q.trim().toLowerCase();
    const list = needle ? lines.filter((l) => l.toLowerCase().includes(needle)) : lines;
    return list.slice(-MAX_SHOWN);
  }, [lines, q]);

  // Автопрокрутка: пока пользователь не ушёл вверх по логу.
  useEffect(() => {
    if (!follow) return;
    const el = ref.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [shown, follow]);

  const onScroll = () => {
    const el = ref.current;
    if (!el) return;
    const bottom = el.scrollHeight - el.scrollTop - el.clientHeight < 32;
    if (bottom !== follow) setFollow(bottom);
  };

  const copy = (source?: string[]) => {
    if (!source && !currentFile) flushGameLogs();
    const text = (source ?? currentFile?.lines ?? useStore.getState().logs[inst.id] ?? EMPTY_LINES).join('\n');
    void navigator.clipboard
      .writeText(text)
      .then(() => useStore.getState().toastMsg(t('Лог скопирован')))
      .catch(() => useStore.getState().toastMsg(t('Не удалось скопировать лог')));
  };

  const clear = () => {
    ++revision.current;
    setLoading(false);
    if (currentFile) setFileLog({ ...currentFile, lines: [] });
    else clearGameLog(inst.id);
    useStore.getState().toastMsg(t('Консоль очищена'));
  };

  return (
    <div>
      <h2 style={{ marginTop: 0 }}>{t('Консоль')}</h2>
      <p className="hint" style={{ marginBottom: 14 }}>
        {t(
          'Лог игры этого профиля: ошибки и предупреждения подсвечены. Пока игра запущена, строки идут в реальном времени; после перезапуска лаунчера виден хвост latest.log.',
        )}
      </p>

      <div className="con-panel">
        <div className="con-bar">
          <span className={'con-dot' + (live ? ' on' : '')} />
          <span className="con-state">
            {running && (stopping || !live)
              ? <LaunchStatus pct={pct} stopping={stopping} live={live} />
              : live ? t('Игра запущена') : fromFile ? t('из latest.log')
                : liveLines.length > 0 ? t('Лог прошлого запуска') : t('Игра не запущена')}
          </span>
          <input
            className="con-q"
            type="text"
            value={q}
            placeholder={t('Поиск по логу')}
            onChange={(e) => setQ(e.target.value)}
          />
          <span className="con-count">
            {shown.length}
            {q.trim() ? ` / ${lines.length}` : ''} {t('строк')}
          </span>
          <button className="btn sm" onClick={() => copy()} disabled={lines.length === 0}>
            {t('Копировать')}
          </button>
          {previousLines.length > 0 && (
            <button className="btn sm" onClick={() => copy(previousLines)}>
              {t('Копировать лог прошлого запуска')}
            </button>
          )}
          {fromFile && liveLines.length > 0 && (
            <button type="button" className="btn sm" onClick={() => {
              ++revision.current;
              setLoading(false);
              setFileLog(null);
            }}>
              {t('Показать вывод процесса')}
            </button>
          )}
          <button className="btn sm" onClick={loadFile} disabled={loading || running}>
            {loading ? '…' : t('Обновить')}
          </button>
          <button
            className="btn sm"
            onClick={() =>
              void api.openLogsFolder(inst.id).catch((e) => useStore.getState().toastMsg(String(e)))
            }
          >
            {t('Папка логов')}
          </button>
          <button className="btn sm" onClick={clear} disabled={lines.length === 0}>
            {t('Очистить')}
          </button>
          {!follow && (
            <button
              className="btn sm"
              onClick={() => {
                const el = ref.current;
                if (el) el.scrollTop = el.scrollHeight;
                setFollow(true);
              }}
            >
              {t('Вниз')}
            </button>
          )}
          <button className="btn sm pr" disabled={stopping} onClick={() => void playInstance(inst.id)}>
            {running ? t('Остановить') : t('Играть')}
          </button>
        </div>

        <div className="con-body" ref={ref} onScroll={onScroll}>
          {shown.length === 0 ? (
            <div className="con-empty">
              {q.trim()
                ? t('По запросу ничего не найдено.')
                : loading
                  ? t('Читаю лог…')
                  : t('Логов пока нет — запустите игру.')}
            </div>
          ) : (
            shown.map((line, i) => (
              <div className={lineClass(line)} key={i}>
                {line || ' '}
              </div>
            ))
          )}
        </div>

        <div className="con-foot">
          <span>{t('Показаны последние {n} строк', { n: MAX_SHOWN })}</span>
          <span>{follow ? t('Автопрокрутка включена') : t('Автопрокрутка выключена')}</span>
        </div>
      </div>
    </div>
  );
}
