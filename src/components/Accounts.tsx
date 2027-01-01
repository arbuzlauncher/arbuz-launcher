import { useShallow } from 'zustand/react/shallow';
import { AccountListNotice } from './AccountListNotice';
import { removeSavedAccount, selectAccount } from '../lib/accountSelection';
import { useEffect, useState } from 'react';
import { api, type Account, type AccountStatus } from '../lib/api';
import { useT } from '../lib/i18n';
import { ACCOUNT_LABEL } from '../lib/labels';
import { askConfirm, useStore } from '../store';
import { Avatar } from './Controls';

export function Accounts() {
  const s = useStore(useShallow(s => ({
    accounts: s.accounts,
    activeId: s.config.activeAccount,
    set: s.set,
    skins: s.skins,
  })));
  const t = useT();
  const activeId = s.activeId;
  const [status, setStatus] = useState<Record<string, AccountStatus | 'checking'>>({});
  const accounts = s.accounts;
  const [revision, retryStatus] = useState(0);

  useEffect(() => {
    let alive = true;
    const list = accounts.filter((a) => a.kind !== 'offline');
    setStatus(Object.fromEntries(list.map((a) => [a.id, 'checking'])));
    for (const account of list) {
      void api.accountStatus(account.id).then(
        (result) => { if (alive) setStatus((prev) => ({ ...prev, [account.id]: result })); },
        () => { if (alive) setStatus((prev) => ({ ...prev, [account.id]: 'unknown' })); },
      );
    }
    return () => { alive = false; };
  }, [accounts, revision]);

  const pick = async (id: string) => {
    try {
      await selectAccount(id);
    } catch (e) {
      useStore.getState().toastMsg(String(e));
    }
  };

  const remove = async (a: Account) => {
    const ok = await askConfirm({
      title: t('Удалить аккаунт?'),
      text: t('Аккаунт {name} будет удалён с этого компьютера.', { name: a.name }),
      yes: t('Удалить'),
      danger: true,
    });
    if (!ok) return;
    try {
      await removeSavedAccount(a.id);
    } catch (e) {
      useStore.getState().toastMsg(String(e));
    }
  };

  const add = (p: 'ms' | 'ely' | 'off' | 'lsk') => s.set({ modal: { p }, menu: false });
  const relogin = (account: Account) => {
    switch (account.kind) {
      case 'microsoft': return add('ms');
      case 'elyby': return add('ely');
      case 'littleskin': return add('lsk');
      case 'plugin':
        // Older accounts may predate provider metadata. Show the provider
        // picker rather than ever directing those users to an unrelated service.
        return s.set({
          modal: account.pluginProvider && account.pluginOwner
            ? { p: 'plug', provider: account.pluginProvider, owner: account.pluginOwner }
            : { p: 'pick' },
          menu: false,
        });
      case 'offline': return;
    }
  };

  return (
    <div className="screen">
      <div className="screen-title">{t('Аккаунты')}</div>
      <div className="screen-sub">{t('Войдите через Microsoft или Ely.by, или играйте без аккаунта.')}</div>

      <div className="acc-list" style={{ marginTop: 18 }}>
        {s.accounts.map((a) => {
          const on = a.id === activeId;
          const st = status[a.id];
          const expired = st === 'expired';
          return (
            <div className={'acc-card' + (on ? ' on' : '')} key={a.id}>
              <Avatar name={a.name} skin={s.skins[a.id]} size={46} />
              <div className="acc-info">
                <b>{a.name}</b>
                <small>
                  <span className="acc-type">{t(ACCOUNT_LABEL[a.kind])}</span>
                  {a.kind === 'microsoft' && st === 'ok' && <span className="acc-ok">✓ {t('Лицензия')}</span>}
                  {expired && <span className="acc-bad">! {t('Сессия истекла')}</span>}
                  {st === 'unknown' && <span className="hint">{t('Не удалось проверить')}</span>}
                  {st === 'checking' && <span className="hint">{t('Проверяю…')}</span>}
                </small>
              </div>
              <div className="row g8">
                {expired ? (
                  <button className="btn sm pr" onClick={() => relogin(a)}>
                    {t('Войти заново')}
                  </button>
                ) : (
                  <button className={'btn sm' + (on ? ' acc-on' : ' pr')} disabled={on} onClick={() => void pick(a.id)}>
                    {on ? t('Активный') : t('Использовать')}
                  </button>
                )}
                {st === 'unknown' && <button className="btn sm" onClick={() => retryStatus((n) => n + 1)}>
                  {t('Повторить проверку')}
                </button>}
                <button className="btn sm danger" onClick={() => void remove(a)}>
                  {t('Удалить')}
                </button>
              </div>
            </div>
          );
        })}
        <AccountListNotice />
      </div>

      <div className="acc-add-title">{t('Добавить аккаунт').toUpperCase()}</div>
      <div className="acc-add">
        <button className="btn" onClick={() => add('ms')}>
          + Microsoft
        </button>
        <button className="btn" onClick={() => add('ely')}>
          + Ely.by
        </button>
        <button className="btn" onClick={() => add('lsk')}>
          + LittleSkin
        </button>
        <button className="btn" onClick={() => add('off')}>
          + {t('Offline-аккаунт')}
        </button>
      </div>
    </div>
  );
}
