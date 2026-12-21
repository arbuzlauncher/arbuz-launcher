// Экспериментальные: движок тем (внешние theme.json + CSS и темы плагинов).
import { useCallback, useEffect, useRef, useState } from 'react';
import { open } from '@tauri-apps/plugin-dialog';
import { api, type ThemePack } from '../lib/api';
import { useT } from '../lib/i18n';
import { activeThemeOverlay, askConfirm, useStore } from '../store';
import { Toggle } from './Controls';

export function ThemeEnginePanel() {
  const t = useT();
  const enabled = useStore((s) => s.config.themeEngine);
  const requested = useStore((s) => s.config.themePack);
  const applied = useStore(activeThemeOverlay)?.id;
  const [themes, setThemes] = useState<ThemePack[]>([]);
  const [busy, setBusy] = useState(false);
  const registryTick = useStore((s) => s.themeCatalogRevision);
  const listRequest = useRef(0);

  const load = useCallback(async () => {
    const request = ++listRequest.current;
    try {
      const list = await api.themesList();
      if (request === listRequest.current) setThemes(list);
    } catch (e) {
      if (request === listRequest.current) useStore.getState().toastMsg(String(e));
    }
  }, []);

  useEffect(() => {
    void load();
    return () => { ++listRequest.current; };
  }, [load, enabled, registryTick]);

  const apply = (id: string) => {
    const st = useStore.getState();
    if (st.config.experimentalThemes && st.config.themeEngine && st.config.themePack === id) {
      st.set({ themeRevision: st.themeRevision + 1 });
      return;
    }
    // Persist only the package identity. The app resolves its presentation as
    // an overlay; personal colours, layout and the selected preset stay intact.
    st.setConfig({ ...st.config, experimentalThemes: true, themeEngine: true, themePack: id });
  };

  const refresh = () => {
    void load();
    const st = useStore.getState();
    if (st.config.themePack) st.set({ themeRevision: st.themeRevision + 1 });
  };

  const disable = () => {
    const st = useStore.getState();
    st.setConfig({ ...st.config, themeEngine: false, themePack: '' });
  };

  const install = async () => {
    try {
      const p = await open({
        multiple: false,
        directory: false,
        filters: [{ name: 'Arbuz Theme', extensions: ['arbtheme'] }],
      });
      if (typeof p !== 'string') return;
      setBusy(true);
      const id = await api.themeInstall(p);
      const st = useStore.getState();
      if (st.config.experimentalThemes && st.config.themeEngine && st.config.themePack === id) {
        st.set({ themeRevision: st.themeRevision + 1 });
      }
      await load();
      useStore.getState().toastMsg(t('Тема установлена: {id}', { id }));
    } catch (e) {
      useStore.getState().toastMsg(String(e));
    } finally {
      setBusy(false);
    }
  };

  const remove = async (theme: ThemePack) => {
    const ok = await askConfirm({
      title: t('Удалить тему?'),
      text: t('Тема {name} исчезнет из списка. Все её файлы останутся в папке резервных копий.', { name: theme.name }),
      yes: t('Удалить'),
      danger: true,
    });
    if (!ok) return;
    try {
      const backup = await api.themeRemove(theme.id);
      if (useStore.getState().config.themePack === theme.id) disable();
      await load();
      useStore.getState().toastMsg(t('Копия темы сохранена: {path}', { path: backup }));
    } catch (e) {
      useStore.getState().toastMsg(String(e));
    }
  };

  return (
    <>
      <div className="sw">
        <span>{t('Движок тем')}</span>
        <Toggle
          label={t('Движок тем')}
          on={enabled}
          onClick={() => {
            if (enabled) disable();
            else {
              const st = useStore.getState();
              st.setConfig({ ...st.config, themeEngine: true });
            }
          }}
        />
      </div>
      <div className="hint" style={{ paddingBottom: 10 }}>
        {t('Темы из папки themes: палитра, шрифт, радиусы и свой CSS.')}
      </div>

      {enabled && (
        <div className="theme-engine">
          <div className="row g8" style={{ flexWrap: 'wrap', marginBottom: 10 }}>
            <button className="btn sm" disabled={busy} onClick={() => void install()}>
              {t('Установить тему')}
            </button>
            <button className="btn sm" onClick={() => void api.themeOpenFolder()}>
              {t('Папка тем')}
            </button>
            <button className="btn sm" disabled={busy} onClick={refresh}>
              {t('Обновить')}
            </button>
            {requested && (
              <button className="btn sm" onClick={disable}>
                {t('Сбросить тему')}
              </button>
            )}
          </div>

          <div className="theme-engine-grid">
            {themes.map((theme) => (
              <div
                key={theme.id}
                className={'theme-engine-card' + (applied === theme.id ? ' on' : '')}
                onClick={() => void apply(theme.id)}
              >
                <div
                  className="theme-engine-preview"
                  style={{
                    background: theme.colors.bg ?? '#1a1b1e',
                    color: theme.colors.on ?? '#fff',
                    borderRadius: Math.max(4, Math.min(18, theme.radius + 4)),
                  }}
                >
                  <i style={{ background: theme.colors.sbg ?? '#111' }} />
                  <div>
                    <b style={{ background: theme.colors.pri ?? '#5fb339' }} />
                    <span style={{ background: theme.colors.s1 ?? '#222' }} />
                    <span style={{ background: theme.colors.s2 ?? '#333' }} />
                  </div>
                </div>
                <div className="theme-engine-meta">
                  <div>
                    <b>{theme.name}</b>
                    <span className="hint">
                      {theme.plugin ? t('плагин') : t('пользовательская')}
                      {theme.layout && theme.layout !== 'default' ? ` · ${theme.layout}` : ''}
                    </span>
                  </div>
                  <div className="tcard-dots">
                    {[theme.colors.pri, theme.colors.ter, theme.colors.s3, theme.colors.sbg]
                      .filter(Boolean)
                      .map((c, i) => (
                        <i key={i} style={{ background: c }} />
                      ))}
                  </div>
                </div>
                {!theme.plugin && (
                  <button
                    className="btn sm theme-engine-del"
                    onClick={(e) => {
                      e.stopPropagation();
                      void remove(theme);
                    }}
                  >
                    {t('Удалить')}
                  </button>
                )}
              </div>
            ))}
          </div>
          {themes.length === 0 && <div className="hint">{t('Тем пока нет')}</div>}
        </div>
      )}
    </>
  );
}
