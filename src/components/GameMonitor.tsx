// Живой мониторинг процесса игры (Б4): RAM и CPU по PID, график за сессию.
// FPS не показываем — из процесса игры его достать нельзя.
import { useCallback, useSyncExternalStore } from 'react';
import { api, type MonitorSample } from '../lib/api';
import { useT } from '../lib/i18n';
import { useStore } from '../store';

/** Точка графика: секунда от старта опроса, RAM МБ, CPU %. */
export interface MonitorPoint {
  t: number;
  ram: number;
  cpu: number;
}

const POLL_MS = 2000;
/** Максимум точек графика (около 10 минут при опросе раз в 2 с).
 * Дальше — прореживание: выкидываем каждую вторую точку. */
const MAX_POINTS = 300;

type Reading = { sample: MonitorSample | null | undefined; points: MonitorPoint[] };
type Monitor = {
  reading: Reading;
  listeners: Set<() => void>;
  stop: () => void;
};

const EMPTY_READING: Reading = { sample: undefined, points: [] };
const monitors = new Map<string, Monitor>();

function subscribeMonitor(key: string, id: string, listener: () => void): () => void {
  let monitor = monitors.get(key);
  if (!monitor) {
    // The independent native benchmark keeps running even with no visible UI.
    let timer: number | undefined;
    let pending = false;
    const current: Monitor = {
      reading: EMPTY_READING,
      listeners: new Set(),
      stop() {
        window.clearTimeout(timer);
        document.removeEventListener('visibilitychange', visibility);
      },
    };
    const startedAt = performance.now();
    const tick = async () => {
      if (document.hidden || pending) return;
      pending = true;
      const sample = await api.gameMonitor(id).catch(() => null);
      pending = false;
      if (document.hidden || monitors.get(key) !== current) return;
      let points = current.reading.points;
      if (sample?.found) {
        points = [...points, {
          t: Math.round((performance.now() - startedAt) / 1000),
          ram: sample.ramMb,
          cpu: sample.cpuPct,
        }];
        if (points.length > MAX_POINTS) points = points.filter((_, i) => i % 2 === 0 || i === points.length - 1);
      }
      current.reading = { sample, points };
      timer = window.setTimeout(tick, POLL_MS);
      for (const notify of current.listeners) notify();
    };
    function visibility() {
      window.clearTimeout(timer);
      if (!document.hidden) void tick();
    }
    monitor = current;
    monitors.set(key, current);
    document.addEventListener('visibilitychange', visibility);
    void tick();
  }
  monitor.listeners.add(listener);
  return () => {
    monitor.listeners.delete(listener);
    if (monitor.listeners.size) return;
    monitor.stop();
    monitors.delete(key);
  };
}

/** The strip and console share one sampling loop for each game session. */
function useGameMonitor(id: string, live: boolean) {
  const session = useStore(s => s.launchSessions[id]);
  const key = live ? JSON.stringify([id, session ?? null]) : null;
  const subscribe = useCallback((listener: () => void) =>
    key === null ? () => {} : subscribeMonitor(key, id, listener), [key, id]);
  const getSnapshot = () => (key === null ? undefined : monitors.get(key)?.reading) ?? EMPTY_READING;
  return useSyncExternalStore(subscribe, getSnapshot);
}

/** Компактная строка «RAM · CPU» для нижней панели. */
export function MonitorStrip({ id }: { id: string }) {
  const live = useStore((s) => s.live[id] === true);
  const { sample } = useGameMonitor(id, live);
  const t = useT();
  if (!live || !sample?.found) return null;
  return (
    <span className="hint bottom-monitor">
      {t('RAM {r} · CPU {c}%', { r: gbShort(sample.ramMb), c: Math.round(sample.cpuPct) })}
    </span>
  );
}

function gbShort(mb: number): string {
  return mb >= 1024 ? `${(mb / 1024).toFixed(1)} ГБ` : `${mb} МБ`;
}

/** Панель с текущими значениями и SVG-графиком за сессию. */
export function MonitorPanel({ id }: { id: string }) {
  const live = useStore((s) => s.live[id] === true);
  const { sample, points } = useGameMonitor(id, live);
  const t = useT();

  const w = 560;
  const h = 64;
  const path = (pick: (p: MonitorPoint) => number, max: number): string => {
    if (points.length < 2) return '';
    const maxT = Math.max(points[points.length - 1].t, 1);
    return points
      .map((p, i) => {
        const x = (p.t / maxT) * w;
        const y = h - Math.min(pick(p) / max, 1) * (h - 6) - 2;
        return `${i === 0 ? 'M' : 'L'}${x.toFixed(1)},${y.toFixed(1)}`;
      })
      .join(' ');
  };
  const ramMax = Math.max(0, ...points.map((p) => p.ram));
  const cpuMax = 100;

  return (
    <div className="row" style={{ alignItems: 'center', gap: 14, padding: '8px 14px', flexWrap: 'wrap' }}>
      <b style={{ fontWeight: 600, fontSize: 13 }}>
        {!live ? t('Процесс завершён') : sample === undefined ? t('Получаю данные процесса…')
          : sample?.found ? `${gbShort(sample.ramMb)} · CPU ${Math.round(sample.cpuPct)}%`
            : t('Данные процесса недоступны')}
      </b>
      <svg width={w} height={h} style={{ background: 'var(--s1, #212225)', borderRadius: 6, flex: 1, minWidth: 220 }} viewBox={`0 0 ${w} ${h}`} preserveAspectRatio="none">
        <path d={path((p) => p.ram, Math.max(ramMax, 1024))} fill="none" stroke="var(--pri)" strokeWidth="2" />
        <path d={path((p) => p.cpu, cpuMax)} fill="none" stroke="var(--warn, #d9a63a)" strokeWidth="1.5" opacity="0.8" />
      </svg>
      {points.length > 0 && (
        <span className="hint" style={{ whiteSpace: 'nowrap' }}>
          {t('RAM до {r} · CPU до {c}% · точек: {n}', {
            r: gbShort(Math.round(ramMax)),
            c: Math.round(Math.max(0, ...points.map((p) => p.cpu))),
            n: points.length,
          })}
        </span>
      )}
    </div>
  );
}
