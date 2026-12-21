import { useT } from '../lib/i18n';
import { stat } from '../lib/launch';

/** The visible controls share the same preparation/cancellation presentation. */
export function LaunchStatus({ pct, stopping, live }: { pct?: number; stopping?: boolean; live?: boolean }) {
  const t = useT();
  if (stopping) return <small className="launch-state" role="status">{t('Останавливаю…')}</small>;
  if (live || pct === undefined) return null;
  const n = Math.round(pct);
  const stage = stat(pct);
  return (
    <small className="launch-state" role="progressbar" aria-label={stage}
      aria-valuenow={n} aria-valuemin={0} aria-valuemax={100}
    >{stage} {n}%</small>
  );
}
