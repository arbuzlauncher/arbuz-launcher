import { refreshSavedAccounts } from '../lib/accountSelection';
import { useT } from '../lib/i18n';
import { useStore } from '../store';

/** Shared by the Accounts page and the quick switcher. */
export function AccountListNotice() {
  const status = useStore((s) => s.accountListStatus);
  const error = useStore((s) => s.accountListError);
  const empty = useStore((s) => s.accounts.length === 0);
  const t = useT();
  if (status === 'error') return (
    <div role="alert" className="hint" style={{ padding: 12 }}>
      <div>{t('Не удалось прочитать список аккаунтов')}{error && ': ' + error}</div>
      <button type="button" className="btn sm" onClick={() => void refreshSavedAccounts().catch(() => {})}>{t('Повторить')}</button>
    </div>
  );
  if (!empty) return null;
  return <div role="status" className="hint" style={{ padding: 12 }}>
    {status === 'loading' ? t('Загрузка аккаунтов…') : t('Аккаунтов пока нет')}
  </div>;
}
