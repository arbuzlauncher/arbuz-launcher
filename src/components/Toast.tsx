import { useStore } from '../store';

export function Toast() {
  const toast = useStore((s) => s.toast);
  return (
    <>
      <div className="sr-only" role="status" aria-live="polite" aria-atomic="true">{toast}</div>
      {toast && <div className="toast" aria-hidden="true">{toast}</div>}
    </>
  );
}
