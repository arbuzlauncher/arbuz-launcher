// Выпадающее меню аккаунтов (.pop из макета, строка ovl())
import { useLayoutEffect, useRef, type CSSProperties } from 'react';
import { ACCOUNT_LABEL } from '../lib/labels';
import { api } from '../lib/api';
import { useT } from '../lib/i18n';
import { useStore, askConfirm, flushConfig } from '../store';
import { Avatar } from './Controls';

export function AccountMenu() {
  const open = useStore((s) => s.menu);
  const accounts = useStore((s) => s.accounts);
  const skins = useStore((s) => s.skins);
  const activeId = useStore((s) => s.config.activeAccount);
  const t = useT();

  const panel = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const root = panel.current;
    if (!open || !root) return;
    const trigger = document.getElementById('account-menu-trigger');
    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.defaultPrevented || useStore.getState().confirm) return;
      event.preventDefault();
      useStore.getState().set({ menu: false });
    };
    (root.querySelector<HTMLElement>('[aria-current="true"]') ?? root.querySelector('button'))?.focus();
    window.addEventListener('keydown', closeOnEscape);
    return () => {
      window.removeEventListener('keydown', closeOnEscape);
      if (!useStore.getState().modal && (root.contains(document.activeElement) || document.activeElement === document.body)) trigger?.focus();
    };
  }, [open]);

  if (!open) return null;

  const pick = async (id: string) => {
    try {
      // Отложенные настройки должны лечь на диск до смены аккаунта, иначе
      // старый снимок config.json может вернуть прежний activeAccount.
      await flushConfig();
      await api.setActiveAccount(id);
      const st = useStore.getState();
      st.set({ menu: false, config: { ...st.config, activeAccount: id } });
    } catch (e) {
      useStore.getState().toastMsg(String(e));
    }
  };

  // «Выход»: удаляем активный аккаунт вместе с его токенами в keyring.
  const logout = async () => {
    const acc = accounts.find((a) => a.id === activeId) ?? accounts[0];
    if (!acc) return;
    const ok = await askConfirm({
      title: t('Выйти из аккаунта?'),
      text: t('Аккаунт {name} и сохранённые токены будут удалены с этого компьютера.', { name: acc.name }),
      yes: t('Выйти'),
      danger: true,
    });
    if (!ok) return;
    try {
      await flushConfig();
      await api.removeAccount(acc.id);
      const list = await api.listAccounts();
      const st = useStore.getState();
      st.set({
        accounts: list,
        menu: false,
        config: { ...st.config, activeAccount: list[0]?.id ?? null },
      });
    } catch (e) {
      useStore.getState().toastMsg(String(e));
    }
  };

  return (
    <>
      <div
        style={{ position: 'absolute', inset: 0, zIndex: 5 }}
        onClick={() => useStore.getState().set({ menu: false })}
      />
      <div id="account-menu" className="pop" ref={panel} role="group" aria-label={t('Аккаунты')}>
        {accounts.map((a, i) => (
          <button type="button" className="it" key={a.id} style={{ '--i': i } as CSSProperties} aria-current={a.id === activeId ? 'true' : undefined} onClick={() => void pick(a.id)}>
            <Avatar name={a.name} skin={skins[a.id]} size={32} />
            <span style={{ flex: 1, minWidth: 0 }}>
              <b style={{ fontWeight: 500 }}>{a.name}</b>
              <span className="hint" style={{ display: 'block' }}>{t(ACCOUNT_LABEL[a.kind])}</span>
            </span>
            {a.id === activeId && (
              <span className="hint" style={{ color: 'var(--pri)', fontWeight: 600 }}>
                {t('Активный')}
              </span>
            )}
          </button>
        ))}
        {accounts.length === 0 && (
          <div className="hint" style={{ padding: '10px 12px' }}>
            {t('Аккаунтов пока нет')}
          </div>
        )}
        <button
          type="button"
          className="it"
          style={{ color: 'var(--pri)', fontWeight: 500 }}
          onClick={() => useStore.getState().set({ menu: false, modal: { p: 'pick' } })}
        >
          {'+ '}{t('Добавить аккаунт')}
        </button>
        {accounts.length > 0 && (
          <button type="button" className="it" style={{ color: 'var(--onv)', fontWeight: 500 }} onClick={() => void logout()}>
            {t('Выйти')}
          </button>
        )}
      </div>
    </>
  );
}
