// Нижняя панель: текущая установка (с быстрым выбором), большая кнопка PLAY и действия.
import { useId, useRef, useState, type CSSProperties } from 'react';
import { api } from '../lib/api';
import { pi } from '../lib/art';
import { homeAccent, playAccent, profileAppearance } from '../lib/home-appearance';
import { useT } from '../lib/i18n';
import { isRunning, playInstance } from '../lib/launch';
import { LOADER_LABEL } from '../lib/labels';
import { Icon } from '../lib/nav-icons';
import { MaterialIcon } from '../lib/material-icons';
import { monetLike } from '../lib/theme';
import { effectiveStyle, curAccount, curInstance, iconUrl, useArtTheme, useStore } from '../store';
import { Avatar } from './Controls';
import { MonitorStrip } from './GameMonitor';
import { LaunchStatus } from './LaunchStatus';
import { PluginSlot } from './PluginUi';

export function BottomBar() {
  const t = useT();
  const theme = useArtTheme();
  const [open, setOpen] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);
  const pickerId = useId();
  const closePicker = (restoreFocus = false) => {
    setOpen(false);
    if (restoreFocus) trigger.current?.focus();
  };
  const inst = useStore(curInstance);
  const view = useStore(s => s.view);
  const appearance = useStore(s => profileAppearance(s.config.homeProfiles, inst?.id));
  const profileList = useStore(s => open ? s.instances : null);
  const run = useStore(s => !!inst && isRunning(s, inst.id));
  const live = useStore(s => inst ? s.live[inst.id] : undefined);
  const pct = useStore(s => inst ? s.running[inst.id] : undefined);
  const stopping = useStore(s => inst ? s.stopping[inst.id] : undefined);
  const acc = useStore(curAccount);
  const skin = useStore(s => acc ? s.skins[acc.id] : null);
  const dataRoot = useStore(s => s.dataRoot);
  const iconBust = useStore(s => inst ? s.iconBust[inst.id] : undefined);
  const monet = monetLike(useStore(effectiveStyle));
  const set = useStore(s => s.set);
  if (!inst) return null;
  const accent = view === 'home' ? homeAccent(appearance?.accent) : undefined;
  const tone =
    inst.icon || inst.iconPreset ? (
      pi(
        {
          biome: inst.biome,
          icon: iconUrl(dataRoot, inst.id, inst.icon, iconBust),
          preset: inst.iconPreset,
        },
        42,
        0,
        theme,
      )
    ) : (
      <Avatar name={acc?.name ?? '?'} skin={skin} size={42} />
    );

  return (
    <div className="bottom" data-plugin-el="bottom">
      <div className="bottom-profile-picker"
        onBlur={e => { if (!e.currentTarget.contains(e.relatedTarget)) closePicker(); }}
        onKeyDown={e => {
          if (e.key !== 'Escape' || !open) return;
          e.preventDefault();
          e.stopPropagation();
          closePicker(true);
        }}>
        <button ref={trigger} type="button" className="bottom-cur" data-plugin-el="bottom.current"
          aria-expanded={open} aria-controls={open ? pickerId : undefined} onClick={() => setOpen(v => !v)}>
          <span className="inst-tone">{tone}</span>
          <span className="bottom-cur-info">
            <b title={inst.name}>{inst.name}</b>
            <small>
              {inst.mcVersion} · {LOADER_LABEL[inst.loader]}
            </small>
          </span>
          <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
            <path d={open ? 'M6 15l6-6 6 6' : 'M6 9l6 6 6-6'} />
          </svg>
        </button>

        {open && (
          <>
            <div className="menu-backdrop" onClick={() => closePicker()} />
            <div className="bottom-pick" id={pickerId} role="group" aria-label={t('Версия для игры')}>
              <div className="bottom-pick-lb">{t('Версия для игры')}</div>
              {profileList?.map((x) => (
                <button
                  key={x.id}
                  type="button"
                  className={'bottom-pick-item' + (x.id === inst.id ? ' on' : '')}
                  onClick={() => {
                    set({ sel: x.id });
                    closePicker(true);
                  }}
                >
                  <b>{x.name}</b>
                  <small>
                    {x.mcVersion} · {LOADER_LABEL[x.loader]}
                  </small>
                </button>
              ))}
              <button
                type="button"
                className="bottom-pick-item more"
                onClick={() => {
                  set({ view: 'installs', menu: false });
                  closePicker(true);
                }}
              >
                <b>{t('Все установки')}</b>
              </button>
            </div>
          </>
        )}
      </div>

      <div className="bottom-mid">
        {live && !stopping && <MonitorStrip id={inst.id} />}
        <LaunchStatus pct={pct} stopping={stopping} live={live} />
        <button
          type="button"
          className={'bottom-play' + (run ? ' run' : '') + (accent ? ' home-profile-play' : '')}
          style={playAccent(accent) as CSSProperties | undefined}
          data-plugin-el="bottom.play"
          disabled={stopping}
          onClick={() => void playInstance(inst.id, null)}
        >
          {run ? t('Стоп') : t('Играть').toUpperCase()}
        </button>
      </div>

      <div className="bottom-actions" data-plugin-el="bottom.actions">
        <PluginSlot slot="bottom.actions" props={{ view: view }} className="bottom-plugin-slot" />
        <button
          type="button"
          className="btn"
          title={t('Открыть папку')}
          onClick={() => void api.openInstanceFolder(inst.id).catch((e) => useStore.getState().toastMsg(String(e)))}
        >
          {monet ? <MaterialIcon name="folder_open" size={22} /> : <Icon name="folder" size={18} />}
        </button>
        <button
          type="button"
          className="btn"
          title={t('Контент')}
          onClick={() => set({ view: 'p', sel: inst.id, tab: 'mods', sec: 'c', menu: false })}
        >
          {monet ? <MaterialIcon name="extension" size={22} /> : <Icon name="modpacks" size={18} />}
        </button>
        <button
          type="button"
          className="btn"
          title={t('Настройки')}
          onClick={() => set({ view: 'p', sel: inst.id, tab: 'cfg', sec: 'g', menu: false })}
        >
          {monet ? <MaterialIcon name="settings" size={22} /> : <Icon name="settings" size={18} />}
        </button>
      </div>
    </div>
  );
}
