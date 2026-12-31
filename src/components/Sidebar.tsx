import { ACCOUNT_LABEL } from '../lib/labels';
import { useT } from '../lib/i18n';
import { Icon, type IconName } from '../lib/nav-icons';
import { MaterialIcon, type MaterialName } from '../lib/material-icons';
import { monetLike } from '../lib/theme';
import { effectiveStyle, curAccount, useStore, type View } from '../store';
import { Avatar } from './Controls';
import { PluginSlot } from './PluginUi';

const VIEW_ICON: Record<View, IconName> = {
  home: 'home',
  installs: 'folder',
  browse: 'modpacks',
  accounts: 'accounts',
  coop: 'coop',
  app: 'settings',
  p: 'modpacks',
  plugin: 'modpacks',
};

const MATERIAL_ICON: Record<View, MaterialName> = {
  home: 'home',
  installs: 'inventory_2',
  browse: 'extension',
  accounts: 'account_circle',
  coop: 'person_add',
  app: 'settings',
  p: 'extension',
  plugin: 'extension',
};

const PIXEL_PLUGIN_ICON: Record<string, IconName> = {
  home: 'home',
  folder: 'folder',
  installs: 'folder',
  browse: 'modpacks',
  modpacks: 'modpacks',
  accounts: 'accounts',
  settings: 'settings',
  coop: 'coop',
  server: 'server',
};

export function Sidebar() {
  const t = useT();
  const acc = useStore(curAccount);
  const skin = useStore(s => acc ? s.skins[acc.id] : null);
  const monet = monetLike(useStore(effectiveStyle));
  const plugins = useStore(s => s.pluginSidebar);
  const pluginView = useStore(s => s.pluginView);
  const activeView = useStore(s => s.view);
  const menu = useStore(s => s.menu);
  const set = useStore(s => s.set);

  const item = (view: View, label: string) => (
    <button
      key={view}
      type="button"
      data-plugin-el={`sidebar.${view}`}
      className={'side-item' + (activeView === view ? ' on' : '')}
      aria-current={activeView === view ? 'page' : undefined}
      onClick={() => set({ view, menu: false })}
    >
      <span className="side-icon">
        {monet ? <MaterialIcon name={MATERIAL_ICON[view]} size={22} /> : <Icon name={VIEW_ICON[view]} size={20} />}
      </span>
      {label}
    </button>
  );

  return (
    <div id="sb" data-plugin-el="sidebar">
      <button
        type="button"
        data-plugin-el="sidebar.account"
        className="side-acc"
        id="account-menu-trigger"
        aria-expanded={menu}
        aria-controls={menu ? 'account-menu' : undefined}
        onClick={() => set({ menu: !menu })}
      >
        <Avatar name={acc ? acc.name : '?'} skin={skin} size={38} />
        <span style={{ flex: 1, minWidth: 0 }}>
          <b title={acc?.name}>{acc ? acc.name : t('Нет аккаунта')}</b>
          <small>{acc ? t(ACCOUNT_LABEL[acc.kind]) : t('Нажмите, чтобы добавить')}</small>
        </span>
        <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <path d="M6 9l6 6 6-6" />
        </svg>
      </button>

      <div className="side-nav">
        {item('home', t('Главная'))}
        {item('installs', t('Установки'))}
        {item('browse', t('Каталог'))}
        {item('coop', t('Co-op'))}
        {item('accounts', t('Аккаунты'))}
      </div>

      {plugins.length > 0 && (
        <div className="side-nav side-nav-plugins">
          <div className="side-label">{t('Плагины')}</div>
          {plugins.map((p) => {
            const on =
              activeView === 'plugin' &&
              pluginView?.plugin === p.plugin &&
              pluginView?.id === p.id;
            return (
              <button
                key={`${p.plugin}:${p.id}`}
                type="button"
                data-plugin-el={`sidebar.plugin.${p.id}`}
                className={'side-item' + (on ? ' on' : '')}
                title={p.description || p.title}
                onClick={() => set({ view: 'plugin', pluginView: p, menu: false })}
              >
                <span className="side-icon">
                  <Icon name={PIXEL_PLUGIN_ICON[p.icon ?? ''] ?? 'modpacks'} size={20} />
                </span>
                {p.title}
                {p.badge ? <span className="side-badge">{p.badge}</span> : null}
              </button>
            );
          })}
        </div>
      )}

      <div className="side-spacer" />

      <PluginSlot slot="sidebar.extra" props={{ view: activeView }} className="side-nav side-nav-extra" />

      <div className="side-nav">{item('app', t('Настройки'))}</div>
    </div>
  );
}
