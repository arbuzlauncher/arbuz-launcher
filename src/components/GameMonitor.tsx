// Живой мониторинг процесса игры (Б4): RAM и CPU по PID, график за сессию.
// FPS не показываем — из процесса игры его достать нельзя.
import { useEffect, useState } from 'react';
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

type Reading = {
  id: string;
  session: number | undefined;
  sample: MonitorSample | null;
  points: MonitorPoint[];
};
const EMPTY_POINTS: MonitorPoint[] = [];

/** Samples are telemetry, not a notification that the game has stopped. */
export function useGameMonitor(id: string | null, live: boolean) {
  const session = useStore(s => id ? s.launchSessions[id] : undefined);
  const [reading, setReading] = useState<Reading | null>(null);
  useEffect(() => {
    setReading(null);
    if (!id || !live) return;
    const startedAt = Date.now();
    let alive = true;
    let issued = 0;
    let applied = 0;
    const tick = async () => {
      const request = ++issued;
      const sample = await api.gameMonitor(id).catch(() => null);
      if (!alive || request < applied) return;
      applied = request;
      setReading((previous) => {
        let points = previous?.id === id && previous.session === session ? previous.points : EMPTY_POINTS;
        if (sample?.found) {
          points = [...points, {
            t: Math.round((Date.now() - startedAt) / 1000),
            ram: sample.ramMb,
            cpu: sample.cpuPct,
          }];
          if (points.length > MAX_POINTS) points = points.filter((_, i) => i % 2 === 0 || i === points.length - 1);
        }
        return { id, session, sample, points };
      });
    };
    void tick();
    const timer = window.setInterval(() => void tick(), POLL_MS);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  }, [id, live, session]);
  const current = live && reading?.id === id && reading.session === session ? reading : null;
  return { sample: current?.sample, points: current?.points ?? EMPTY_POINTS };
}

/** Компактная строка «RAM · CPU» для нижней панели. */
export function MonitorStrip({ id }: { id: string }) {
  const live = useStore((s) => s.live[id] === true);
  const { sample } = useGameMonitor(live ? id : null, live);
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
  const { sample, points } = useGameMonitor(live ? id : null, live);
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
