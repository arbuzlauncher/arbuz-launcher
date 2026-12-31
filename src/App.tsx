import { refreshSavedAccounts } from './lib/accountSelection';
import { activeThemeOverlay, effectiveStyle, effectiveDark, effectiveCustom } from './store';
import { lazy, Suspense, useEffect, useLayoutEffect, useState } from 'react';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { AccountMenu } from './components/AccountMenu';
import { AddAccountModal } from './components/AddAccountModal';
import { BottomBar } from './components/BottomBar';
import { ConfirmModal } from './components/ConfirmModal';
import { Home } from './components/Home';
import { LayoutEdit } from './components/LayoutEdit';
import { LauncherUpdateModal } from './components/LauncherUpdateModal';
import { McVisualLayer } from './components/McVisualLayer';
import { PluginUiLayer } from './components/PluginUi';
import { Sidebar } from './components/Sidebar';
import { Titlebar } from './components/Titlebar';
import { Toast } from './components/Toast';
import { api, dataRoot } from './lib/api';
import { onBenchSaveError, onGameExit, onGameLog, onGameStart, onLauncherBeforeExit, onLaunchReady, onPluginEvent, onProgress, onSecurityAlert } from './lib/events';
import { applyTheme, normCustom, normStyle, softOf, customFromTheme } from './lib/theme';
import { animActive, applyAnim, mergeAnim, useReducedMotion } from './lib/anim';
import { ensureDictionary, normLang, translate } from './lib/i18n';
import { applyDirection } from './lib/rtl';
import { flushGameLogs, pushLog, refreshConfig, flushPendingSaves, loadContentCounts, loadSkins, refreshInstances, useStore, type StoreState } from './store';
import { currentLaunchEvent, markLaunchReady } from './lib/launch';
import { refreshLauncherUpdate } from './lib/launcherUpdates';
import { receivePluginLog, refreshPluginLogs, refreshPluginRegistry, resetPluginRegistry } from './lib/pluginUiState';

const CrashModal = lazy(() => import('./components/CrashModal').then((module) => ({ default: module.CrashModal })));
const ConsoleModal = lazy(() => import('./components/ConsoleModal').then((module) => ({ default: module.ConsoleModal })));
const Onboarding = lazy(() => import('./components/Onboarding').then((module) => ({ default: module.Onboarding })));
const Accounts = lazy(() => import('./components/Accounts').then((module) => ({ default: module.Accounts })));
const Installations = lazy(() => import('./components/Installations').then((module) => ({ default: module.Installations })));
const AppSettings = lazy(() => import('./components/AppSettings').then((module) => ({ default: module.AppSettings })));
const Catalog = lazy(() => import('./components/Catalog').then((module) => ({ default: module.Catalog })));
const CoopTab = lazy(() => import('./components/CoopTab').then((module) => ({ default: module.CoopTab })));
const ProfileView = lazy(() => import('./components/ProfileView').then((module) => ({ default: module.ProfileView })));
const PluginView = lazy(() => import('./components/PluginView').then((module) => ({ default: module.PluginView })));

export default function App() {
  const view = useStore((s) => s.view);
  const consoleOpen = useStore(s => s.console !== null);
  const crashOpen = useStore(s => s.crash !== null);
  const pluginRoute = useStore((s) => s.pluginView
    ? JSON.stringify([s.pluginView.plugin, s.pluginView.id, s.pluginView.panel]) : '');
  const status = useStore((s) => s.configStatus);
  const [attempt, retry] = useState(0);
  const [readError, setReadError] = useState('');
  const onboarded = useStore((s) => s.config.onboarded);
  const lang = useStore((s) => s.config.lang);
  const dark = useStore(effectiveDark);
  const accent = useStore((s) => s.config.accent);
  const style = useStore(effectiveStyle);
  const custom = useStore(effectiveCustom);
  const anim = useStore((s) => s.config.anim);
  const move = useStore((s) => s.move);
  const reduce = useReducedMotion();
  const checkAppUpd = useStore((s) => s.config.checkLauncherUpdates);

  // Язык меняет не только строки, но и направление записи (RTL для ar/fa/he).
  useEffect(() => {
    applyDirection(lang);
  }, [lang]);

  // Ускоритель оставляем только в русском и английском интерфейсе.
  useEffect(() => {
    if (status !== 'ready' || lang === 'ru' || lang === 'en') return;
    const st = useStore.getState();
    if (st.config.launcherAccel) {
      void st.setConfig({ ...st.config, launcherAccel: false });
    }
  }, [lang, status]);

  // A committed launcher UI with loaded settings, not merely a live PID,
  // acknowledges the new AppImage. No-op on ordinary launches.
  useEffect(() => {
    if (status !== 'ready') return;
    const frame = requestAnimationFrame(() => { void api.launcherUpdateUiReady().catch(() => {}); });
    return () => cancelAnimationFrame(frame);
  }, [status]);

  // Обновления лаунчера: один раз за запуск, если включено в настройках.
  useEffect(() => {
    if (status !== 'ready' || !onboarded || !checkAppUpd) return;
    let alive = true;
    const timer = window.setTimeout(() => {
      void refreshLauncherUpdate('startup', () => alive).catch(() => {});
    }, 2500);
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  }, [status, onboarded, checkAppUpd]);

  // get_config can finish a pending migration and publish profile directories.
  // Read the list after that attempt, even if config itself was unreadable.
  useEffect(() => {
    let alive = true;
    useStore.getState().set({ configStatus: 'loading' });
    void api
      .getConfig()
      .then(async (cfg) => {
        if (!alive) return;
        const lang = cfg.onboarded ? normLang(cfg.lang) : 'en';
        const dictionary = ensureDictionary(lang);
        if (dictionary) await dictionary;
        if (!alive) return;
        useStore.getState().set({ configStatus: 'ready', config: { ...cfg, lang, anim: mergeAnim(cfg.anim), custom: normCustom(cfg.custom) } });
      })
      .catch((e) => {
        if (alive) { setReadError(String(e)); useStore.getState().set({ configStatus: 'failed' }); }
      })
      .then(async () => {
        if (alive) await refreshInstances(() => alive).catch((e) => {
          if (alive) useStore.getState().toastMsg(String(e));
        });
      });
    return () => {
      alive = false;
    };
  }, [attempt]);

  // Отложенная запись настроек не должна теряться при закрытии окна.
  useEffect(() => {
    const report = (error: unknown) => useStore.getState().toastMsg(String(error));
    const flush = () => void flushPendingSaves().catch(report);
    let detached = false;
    let unlisten: (() => void) | undefined;
    void onLauncherBeforeExit((ticket) => {
      void flushPendingSaves().then(
        () => api.exitFlushResult(ticket, true),
        (error) => {
          report(error);
          return api.exitFlushResult(ticket, false);
        },
      ).catch(report);
    }).then((stop) => {
      if (detached) stop();
      else {
        unlisten = stop;
        return api.exitFlushReady();
      }
    }).catch(report);
    const onHide = () => {
      if (document.visibilityState === 'hidden') flush();
    };
    window.addEventListener('pagehide', flush);
    window.addEventListener('beforeunload', flush);
    document.addEventListener('visibilitychange', onHide);
    return () => {
      detached = true;
      unlisten?.();
      window.removeEventListener('pagehide', flush);
      window.removeEventListener('beforeunload', flush);
      document.removeEventListener('visibilitychange', onHide);
      flush();
    };
  }, []);

  // Каталог может писать кэш. Не запускаем запросы к данным, пока выбранная
  // папка недоступна; успешное повторение загрузит сохранённые данные.
  useEffect(() => {
    if (status !== 'ready') return;
    let alive = true;
    // Each result is applied immediately; a slow network request must not
    // block locally stored accounts, RAM information or the data directory.
    const load = <T,>(request: Promise<T>, apply: (value: T) => void) => {
      void request.then((value) => {
        if (alive) apply(value);
      }).catch((e) => {
        if (alive) useStore.getState().toastMsg(String(e));
      });
    };
    load(api.getSystemRamMb(), (systemRamMb) => useStore.getState().set({ systemRamMb }));
    load(dataRoot(), (dataRoot) => useStore.getState().set({ dataRoot }));
    void refreshSavedAccounts(() => alive).catch((e) => { if (alive) useStore.getState().toastMsg(String(e)); });
    return () => {
      alive = false;
    };
  }, [status]);

  // До отрисовки: тема и переменные анимаций должны быть на месте, иначе
  // первый кадр мигнёт дефолтными значениями. Разделено, чтобы перетаскивание
  // точек кривой не пересчитывало палитру.
  useLayoutEffect(() => {
    const el = document.getElementById('win');
    if (el) applyTheme(el, normStyle(style), dark, accent, custom);
  }, [style, dark, accent, custom]);

  useLayoutEffect(() => {
    const el = document.getElementById('win');
    if (el) applyAnim(el, mergeAnim(anim), reduce);
  }, [anim, reduce]);

  // Динамический визуал Minecraft: пересчитываем при смене профиля или версии.
  const mcVisualOn = useStore((s) => s.config.mcVisual);
  const selId = useStore((s) => s.sel);
  useEffect(() => {
    if (!mcVisualOn || !selId) {
      useStore.getState().set({ mcVisual: null });
      return;
    }
    let alive = true;
    void api
      .pluginVisual(selId)
      .then((v) => {
        if (alive) useStore.getState().set({ mcVisual: v });
      })
      .catch(() => {
        if (alive) useStore.getState().set({ mcVisual: null });
      });
    return () => {
      alive = false;
    };
  }, [mcVisualOn, selId]);

  // Движок тем: CSS и layout-атрибут окна.
  const themeEngine = useStore((s) => s.config.experimentalThemes && s.config.themeEngine);
  const themePack = useStore((s) => s.config.themePack);
  const themeRevision = useStore((s) => s.themeRevision);
  const overlay = useStore(activeThemeOverlay);
  const themeCss = overlay?.css ?? '';
  useEffect(() => {
    if (!themeEngine || !themePack) {
      useStore.getState().set({ themeOverlay: null });
      return;
    }
    let alive = true;
    void api.themeLoad(themePack).then(({ theme, css }) => {
      if (alive) useStore.getState().set({ themeOverlay: {
        id: themePack, name: theme.name, css, layout: theme.layout, dark: theme.dark, custom: customFromTheme(theme),
      } });
    }).catch((e) => {
      if (alive) {
        useStore.getState().set({ themeOverlay: null });
        useStore.getState().toastMsg(String(e));
      }
    });
    return () => { alive = false; };
  }, [themeEngine, themePack, themeRevision]);

  useLayoutEffect(() => {
    const el = document.getElementById('win');
    if (!el) return;
    if (overlay) el.dataset.themeLayout = overlay.layout || 'default';
    else delete el.dataset.themeLayout;
  }, [overlay]);

  // Список экранов плагинов — для экспериментального раздела.
  const pluginsEnabled = useStore((s) => s.config.pluginsEnabled);
  useEffect(() => {
    if (!pluginsEnabled) {
      resetPluginRegistry();
      return;
    }
    const load = () => {
      void refreshPluginRegistry({ preserveOpenPanel: true });
      void refreshPluginLogs().catch(() => {});
    };
    load();
    // Python-плагины грузятся в фоне; повторяем первоначальное чтение.
    const timers = [window.setTimeout(load, 1500), window.setTimeout(load, 4000)];
    return () => { for (const timer of timers) window.clearTimeout(timer); };
  }, [pluginsEnabled]);

  // События плагинов и Fractureiser.
  useEffect(() => {
    const un: Array<() => void> = [];
    let closed = false;
    const keep = (u: () => void) => { if (closed) u(); else un.push(u); };
    void onSecurityAlert((p) => {
      const n = p.hits.length;
      const where = p.hits.filter((h) => h.quarantined).length;
      useStore.getState().toastMsg(
        where > 0
          ? `Fractureiser: найдено ${n}, в карантин отправлено ${where}`
          : `Fractureiser: найдено подозрительных файлов — ${n}`,
      );
    }).then(keep);
    void onPluginEvent((p) => {
      const st = useStore.getState();
      if (p.event === 'ui.toast') {
        const msg = p.payload.message;
        if (typeof msg === 'string') st.toastMsg(msg);
      } else if (p.event === 'panel.event') {
        const payload = p.payload as { plugin?: string; event?: string; data?: unknown };
        window.dispatchEvent(new CustomEvent('arbuz-panel-event', { detail: payload }));
      } else if (p.event === 'ui.open_panel') {
        // The native notify envelope carries the owner outside the SDK payload.
        const { plugin, payload } = p.payload as { plugin?: string; payload?: { panel?: string } };
        const panel = payload?.panel;
        const target = typeof panel === 'string' && st.pluginSidebar.find(
          (x) => x.plugin === plugin && (x.panel === panel || x.id === panel),
        );
        if (target) st.set({ view: 'plugin', pluginView: target, menu: false });
      } else if (p.event === 'panel.registered' || p.event === 'command.registered' || p.event === 'sidebar.registered') {
        void refreshPluginRegistry();
      } else if (p.event === 'theme.registered') {
        st.set({
          themeCatalogRevision: st.themeCatalogRevision + 1,
          ...(p.payload.id === st.config.themePack ? { themeRevision: st.themeRevision + 1 } : {}),
        });
      } else if (p.event === 'plugins.changed') {
        // Registry changes include unloads: re-resolve the selected package
        // independently of whether a sidebar/panel request succeeds.
        st.set({ themeCatalogRevision: st.themeCatalogRevision + 1, themeRevision: st.themeRevision + 1 });
        void refreshPluginRegistry();
      } else if (p.event === 'log') {
        const entry = p.payload as unknown as import('./lib/api').PluginLogEntry;
        if (entry && typeof entry.message === 'string') receivePluginLog(entry);
      } else if (p.event === 'config.changed') {
        void refreshConfig().catch((e) => st.toastMsg(String(e)));
      }
    }).then((u) => {
      keep(u);
      if (closed) return;
      // The registry can finish starting between the initial read and listen().
      const st = useStore.getState();
      if (st.config.pluginsEnabled && st.config.themeEngine && st.config.themePack && !st.themeOverlay)
        st.set({ themeRevision: st.themeRevision + 1 });
    });
    return () => { closed = true; un.forEach((u) => u()); };
  }, []);

  const animOn = animActive(mergeAnim(anim), reduce);

  // Для «Скрывать пустые профили» нужно знать число файлов контента в каждом профиле.
  const hideEmpty = useStore((s) => s.config.hideEmpty);
  const instances = useStore((s) => s.instances);
  useEffect(() => {
    if (!hideEmpty) return;
    void loadContentCounts().catch(() => {});
  }, [hideEmpty, instances]);

  // Скины для аватаров аккаунтов — тоже лениво, после первого кадра.
  const accounts = useStore((s) => s.accounts);
  useEffect(() => {
    void loadSkins(accounts).catch(() => {});
  }, [accounts]);

  useEffect(() => {
    const un: Array<() => void> = [];
    let disposed = false;
    const listen = (reg: Promise<() => void>) => void reg.then(u => {
      if (disposed) u();
      else un.push(u);
    }).catch(e => { if (!disposed) useStore.getState().toastMsg(String(e)); });
    const launcherWindow = getCurrentWindow();
    const hideOwners = new Set<string>();
    let hiddenByGame = false;
    let visibility = Promise.resolve();
    const reconcileWindow = () => {
      // Serialize hide/show across rapid start/exit events. If it was already
      // hidden, or a tray action has since shown it, we don't take back focus.
      visibility = visibility.then(async () => {
        if (disposed) return;
        if (hideOwners.size) {
          if (!hiddenByGame && await launcherWindow.isVisible() && hideOwners.size) {
            await launcherWindow.hide();
            hiddenByGame = true;
          }
        } else if (hiddenByGame) {
          const visible = await launcherWindow.isVisible();
          if (disposed || hideOwners.size) return;
          if (!visible) await launcherWindow.show();
          hiddenByGame = false;
          if (!visible && hideOwners.size === 0) await launcherWindow.setFocus();
        }
      }).catch(e => useStore.getState().toastMsg(String(e)));
    };
    const gameOwner = (p: { id: string; session?: number | null }) => JSON.stringify([p.id, p.session ?? null]);
    listen(onLaunchReady(p => markLaunchReady(p.id, p.session)));
    listen(onProgress(p => {
      const st = useStore.getState();
      // Установка сборки идёт под общим id "pack" (ТЗ §11) — показываем плашкой.
      if (p.id === 'pack') {
        st.set({ packPct: p.pct });
        return;
      }
      const current = st.running[p.id];
      if (current === undefined || st.live[p.id] || !Number.isFinite(p.pct)) return;
      const pct = Math.min(100, p.pct);
      if (pct > current) st.set({ running: { ...st.running, [p.id]: pct } });
    }));
    listen(onBenchSaveError(message => useStore.getState().toastMsg(message)));
    listen(onGameLog(p => {
      if (currentLaunchEvent(p.id, p.session)) pushLog(p.id, p.line);
    }));
    listen(onGameStart(p => {
      const st = useStore.getState();
      if (!currentLaunchEvent(p.id, p.session) || st.running[p.id] === undefined || st.live[p.id]) return;
      const patch: Partial<StoreState> = {
        live: { ...st.live, [p.id]: true },
        running: { ...st.running, [p.id]: 100 },
      };
      if (st.config.showConsole && !st.stopping[p.id]) patch.console = p.id;
      st.set(patch);
      if (st.config.closeOnLaunch && !st.stopping[p.id]) {
        hideOwners.add(gameOwner(p));
        reconcileWindow();
      }
    }));
    listen(onGameExit(p => {
      if (hideOwners.delete(gameOwner(p))) reconcileWindow();
      if (!currentLaunchEvent(p.id, p.session)) return;
      flushGameLogs();
      const st = useStore.getState();
      const running = { ...st.running };
      delete running[p.id];
      const live = { ...st.live };
      delete live[p.id];
      const patch: Partial<StoreState> = { running, live };
      if (st.console === p.id) patch.console = null;
      if (p.code !== null && p.code !== 0) patch.crash = { id: p.id, code: p.code };
      st.set(patch);
      void refreshInstances().catch(e => useStore.getState().toastMsg(String(e)));
    }));
    return () => { disposed = true; un.forEach(u => u()); };
  }, []);

  return (
    <div id="win" data-v={softOf(normStyle(style), custom) ? 'b' : 'a'} data-anim={animOn ? 'on' : 'off'} data-move={move ? 'on' : 'off'}>
      {themeCss ? <style id="theme-engine-css">{themeCss}</style> : null}
      <Titlebar />
      {status !== 'ready' ? (
        <main className="screen" aria-busy={status === 'loading'}>
          {status === 'loading' ? <p role="status">{translate(normLang(lang), 'Загрузка…')}</p> : (
            <><p role="alert">{translate(normLang(lang), 'Не удалось прочитать настройки')}: {readError}</p>
            <button type="button" className="btn" onClick={() => retry(n => n + 1)}>{translate(normLang(lang), 'Повторить')}</button></>
          )}
        </main>
      ) : <>
      <McVisualLayer />
      <PluginUiLayer />
      {onboarded ? (
        <div id="body">
          <Sidebar />
          <div id="mn" key={animOn ? 'anim-on' : 'anim-off'} data-plugin-el="main">
            <div className="screen-scroll" key={view} data-plugin-el={`screen.${view}`}>
              <Suspense fallback={<div className="screen hint" role="status">{translate(normLang(lang), 'Загрузка…')}</div>}>
                {view === 'home' ? (
                  <Home />
                ) : view === 'installs' ? (
                  <Installations />
                ) : view === 'coop' ? (
                  <CoopTab />
                ) : view === 'accounts' ? (
                  <Accounts />
                ) : view === 'p' ? (
                  <ProfileView />
                ) : view === 'browse' ? (
                  <Catalog />
                ) : view === 'plugin' ? (
                  <PluginView key={pluginRoute} />
                ) : (
                  <AppSettings />
                )}
              </Suspense>
            </div>
            <BottomBar />
          </div>
        </div>
      ) : (
        <Suspense fallback={<div className="screen hint" role="status">{translate(normLang(lang), 'Загрузка…')}</div>}>
          <Onboarding />
        </Suspense>
      )}
      <Toast />
      <AddAccountModal />
      <ConfirmModal />
      {crashOpen && <Suspense fallback={null}><CrashModal /></Suspense>}
      <LauncherUpdateModal />
      {onboarded && consoleOpen && <Suspense fallback={null}><ConsoleModal /></Suspense>}
      {onboarded && <AccountMenu />}
      {onboarded && <LayoutEdit />}
      </>}
    </div>
  );
}
