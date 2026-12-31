import { flushAccountWrites } from './lib/accountWrites';
import { useEffect, useMemo } from 'react';
import { create } from 'zustand';
import { convertFileSrc } from '@tauri-apps/api/core';
import { api, type Account, type CatalogItem, type Config, type ContentItem, type HomeAppearance, type Instance, type InstancePatch, type JavaInstall, type LauncherUpdate, type McVersion, type Skin, type World } from './lib/api';
import type { ArtTheme } from './lib/art';
import { DEFAULT_CUSTOM, isSignatureStyle, normStyle, visibleStyle } from './lib/theme';
import { cachedAnim } from './lib/anim';

export type View = 'home' | 'installs' | 'accounts' | 'p' | 'app' | 'browse' | 'coop' | 'plugin';
export type Tab = 'play' | 'mods' | 'worlds' | 'shots' | 'cfg';
export type Sec = 'g' | 'j' | 'w' | 'c' | 'p' | 'm' | 'srv' | 's' | 'u' | 'v' | 'sc' | 'sy' | 'bm' | 'lg';
export type Modal =
  | { p: 'ms' | 'ely' | 'off' | 'lsk' | 'pick' }
  | { p: 'plug'; provider: string; owner: string }
  | null;

/** Внутрилаунчерный диалог подтверждения вместо системного window.confirm. */
export interface ConfirmReq {
  title: string;
  text?: string;
  yes?: string;
  no?: string;
  danger?: boolean;
  resolve: (ok: boolean) => void;
}

export const DEFAULT_CONFIG: Config = {
  accent: '#5fb339',
  dark: true,
  style: 'flat',
  lang: 'ru',
  experimentalThemes: false,
  homeWallpaper: null,
  homeProfiles: {},
  onboarded: true,
  activeAccount: null,
  defaultJava: 21,
  closeOnLaunch: false,
  showConsole: true,
  checkLauncherUpdates: true,
  launcherAccel: false,
  proxyEnabled: false,
  proxyKind: 'http',
  proxyHost: '',
  proxyPort: 1080,
  proxyUser: '',
  proxyPass: '',
  closeToTray: true,
  hideEmpty: false,
  modIsolationEnabled: false,
  modIsolationLevel: 'min',
  modIsolationClipboard: true,
  scannerEnabled: false,
  scannerMode: 'normal',
  aiScanner: false,
  serversUrl: '',
  showPlaytimeStats: true,
  sync: null,
  curseforgeApiKey: '',
  aiBuilder: true,
  aiPackLimit: 0,
  aiPackSource: '',
  aiPackModel: '',
  aiProvider: 'opencode',
  aiApiKey: '',
  aiBaseUrl: '',
  aiModel: '',
  pluginsEnabled: false,
  pluginSettings: {},
  themeEngine: false,
  themePack: '',
  mcVisual: false,
  fractureiserGuard: true,
  // До загрузки config.json берём настройки прошлого запуска из localStorage:
  // первый экран не должен дёргаться у тех, кто анимации выключил.
  anim: cachedAnim(),
  custom: { ...DEFAULT_CUSTOM },
  moves: {},
};

type NavEntry = Pick<StoreState, 'view'> & Partial<Pick<StoreState, 'sel' | 'sec' | 'tab' | 'pluginView'>>;
function route(s: Pick<StoreState, 'view' | 'sel' | 'sec' | 'tab' | 'pluginView'>): NavEntry {
  if (s.view === 'p') return { view: 'p', sel: s.sel, sec: s.sec, tab: s.tab };
  if (s.view === 'plugin') return { view: 'plugin', pluginView: s.pluginView };
  return { view: s.view };
}

export interface StoreState {
  view: View;
  tab: Tab;
  sel: string | null;
  sec: Sec;

  instances: Instance[];
  instanceListStatus: 'loading' | 'ready' | 'error';
  instanceListError: string | null;
  accounts: Account[];
  accountListStatus: 'loading' | 'ready' | 'error';
  accountListError: string | null;
  /** id аккаунта -> скин (null = скина нет, рисуется Стив). */
  skins: Record<string, Skin | null>;
  config: Config;
  configStatus: 'loading' | 'ready' | 'failed';
  configSaveError: string | null;
  javas: JavaInstall[];
  javaListStatus: 'idle' | 'loading' | 'ready' | 'error';
  javaListError: string | null;
  systemRamMb: number;
  dataRoot: string;

  running: Record<string, number>;
  stopping: Record<string, boolean>;
  launchSessions: Record<string, number>;
  /** id -> игра запущена (процесс стартовал). */
  live: Record<string, boolean>;
  /** id -> строки лога (максимум 2000). */
  logs: Record<string, string[]>;
  previousLogs: Record<string, string[]>;
  gameDirBusy: Record<string, boolean>;
  /** id профиля, чья консоль открыта. */
  console: string | null;
  /** Профиль, игра которого упала: показываем окно с подсказкой. */
  crash: { id: string; code: number | null } | null;
  /** Список версий Minecraft из list_mc_versions. */
  versions: McVersion[];
  versionCatalog: 'idle' | 'loading' | 'ready' | 'error';
  versionCatalogError: string | null;
  configFileBusy: 'import' | 'export' | null;
  /** Список версий выбранного загрузчика из list_loader_versions. */
  loaderVersions: string[];
  /** Контент выбранного профиля (list_content). */
  content: ContentItem[];
  /** Миры выбранного профиля (list_worlds). */
  worlds: World[];
  worldsLoading: boolean;
  worldsError: string | null;
  contentError: string | null;
  /** id профиля -> число файлов контента (нужно фильтру `hide_empty`). */
  contentCounts: Record<string, number>;
  /** Новости Minecraft с «Главной». */
  toast: string;
  modal: Modal;
  confirm: ConfirmReq | null;
  menu: boolean;
  /** Найденное обновление лаунчера (окно с предложением скачать). */
  appUpdate: LauncherUpdate | null;
  /** Динамический визуал Minecraft для выбранного профиля. */
  mcVisual: import('./lib/api').McVisual | null;
  /** Панели, зарегистрированные плагинами. */
  pluginPanels: import('./lib/api').PluginPanel[];
  /** Пункты сайдбара, зарегистрированные плагинами. */
  pluginSidebar: import('./lib/api').PluginSidebarItem[];
  /** Открытая панель плагина (экран из сайдбара). */
  pluginView: import('./lib/api').PluginSidebarItem | null;
  /** Последние логи плагинов. */
  pluginLogs: import('./lib/api').PluginLogEntry[];
  /** Счётчик, который заставляет PluginUiLayer переприменить патчи. */
  pluginUiTick: number;
  themeRevision: number;
  themeCatalogRevision: number;
  themeOverlay: { id: string; name: string; css: string; layout: string; dark: boolean; custom: Config['custom'] } | null;
  /** Режим расстановки: кнопки можно таскать мышью. */
  move: boolean;
  setMove: (v: boolean) => void;
  /** Счётчик обновлений иконки: сбрасывает кэш картинки в webview. */
  iconBust: Record<string, number>;

  // каталог
  src: string;
  bt: string;
  bq: string;
  bl: string[];
  bc: string[];
  tgt: string | null;
  /** Фильтр версии игры в каталоге (пусто = любая). */
  bv: string;
  /** Сортировка каталога: relevance | downloads | newest | updated. */
  bs: string;
  /** Проект, открытый с главной; каталог забирает его при входе. */
  catalogTarget: CatalogItem | null;
  /** Прогресс установки сборки (id = "pack"). */
  packPct: number | null;
  packName: string;

  // контент профиля
  cq: string;
  flt: string;

  /** История переходов между экранами и позиция в ней (для кнопок ← →). */
  hist: NavEntry[];
  hp: number;
  back: () => void;
  forward: () => void;

  set: (p: Partial<StoreState>) => void;
  setConfig: (cfg: Config) => void;
  toastMsg: (m: string) => void;
}

/** Failed saves remain dirty; callers that depend on the settings wait for a real commit. */
let cfgTimer: number | undefined;
let cfgWrite: Promise<void> | undefined;
let cfgRevision = 0;
const cfgDirty = new Map<keyof Config, number>();
// Keep one revision per field even after acknowledgement: an import can
// complete later than either an ordinary save or a debounced edit.
const lastConfigEdit = new Map<keyof Config, number>();

function markConfigEdits(cfg: Config): boolean {
  const st = useStore.getState();
  if (st.configStatus !== 'ready') return false;
  const fields = (Object.keys(cfg) as (keyof Config)[]).filter(key => cfg[key] !== st.config[key]);
  if (!fields.length) return false;
  const revision = ++cfgRevision;
  for (const key of fields) { cfgDirty.set(key, revision); lastConfigEdit.set(key, revision); }
  return true;
}

let configReadGeneration = 0;
/** Backend config notifications are invalidations, not new UI edits. */
export async function refreshConfig() {
  if (useStore.getState().configStatus !== 'ready') return;
  const generation = ++configReadGeneration;
  // A concurrent edit can complete while the IPC read is in flight. Do not lose
  // the invalidation or roll back the edit; reread the merged, durable snapshot.
  while (generation === configReadGeneration) {
    await flushConfig();
    if (generation !== configReadGeneration) return;
    const before = useStore.getState().config;
    const cfg = await api.getConfig();
    if (generation !== configReadGeneration) return;
    if (useStore.getState().config === before && cfgDirty.size === 0) {
      useStore.getState().set({ config: cfg });
      return;
    }
  }
}

let importQueue: Promise<void> = Promise.resolve();
let pendingSettingsImport: Promise<void> | undefined;
export function importGlobalSettings(path: string): Promise<void> {
  const before = cfgRevision; // intent, not the end of an earlier pending write
  const operation = importQueue.then(async () => {
    await flushConfig();
    const imported = await api.importSettings(path);
    ++configReadGeneration;
    const state = useStore.getState();
    // Import updates global fields only. An earlier IPC snapshot must not
    // replace local profile appearance, including an edit just acknowledged.
    const merged = {
      ...imported,
      activeAccount: state.config.activeAccount,
      homeProfiles: state.config.homeProfiles,
    };
    const newer = [...lastConfigEdit].filter(([, rev]) => rev > before);
    if (newer.length) {
      // Reassert even acknowledged edits: the backend could have taken its
      // import write lock after theirs, independently of response order.
      const rev = ++cfgRevision;
      for (const [field] of newer) {
        Object.assign(merged, { [field]: state.config[field] });
        cfgDirty.set(field, rev);
      }
    }
    state.set({ config: merged });
    if (newer.length) await flushConfig();
  });
  importQueue = operation.catch(() => {});
  pendingSettingsImport = operation;
  const clearImport = () => {
    if (pendingSettingsImport === operation) pendingSettingsImport = undefined;
  };
  void operation.then(clearImport, clearImport);
  return operation;
}

export function hasPendingLaunchConfig(): boolean {
  return cfgDirty.size !== 0 || cfgWrite !== undefined || pendingSettingsImport !== undefined;
}

/** Game startup uses settings only after an already selected import commits. */
export async function flushLaunchConfig(): Promise<void> {
  for (;;) {
    const applying = pendingSettingsImport;
    await applying;
    await flushConfig();
    if (!pendingSettingsImport || pendingSettingsImport === applying) return;
  }
}

function noteSaveError(error: unknown) {
  useStore.getState().toastMsg(String(error));
}

let profileRequest = 0;

export const useStore = create<StoreState>((set, get) => {
  /** Прямая запись без истории — для кнопок «назад/вперёд». */
  const apply = (p: Partial<StoreState>) => set(p);

  /** Запись с историей: смена экрана кладётся в стек (как в браузере). */
  const setSafe = (p: Partial<StoreState>) => {
    const prev = get();
    if (p.sel !== undefined || p.instances !== undefined) {
      const list = p.instances ?? prev.instances;
      const selected = p.sel !== undefined ? p.sel : prev.sel;
      const nextId = list.find((i) => i.id === selected)?.id ?? list[0]?.id;
      if (nextId !== curInstance(prev)?.id) {
        // Do not display (or act on) the previous profile's content.
        profileRequest++;
        p = { content: [], worlds: [], worldsLoading: true, worldsError: null, contentError: null, ...p };
      }
    }
    const next = { ...prev, ...p };
    if (p.hp === undefined && (next.view !== prev.view ||
        (next.view === 'p' && next.sel !== prev.sel) ||
        (next.view === 'plugin' && (next.pluginView?.id !== prev.pluginView?.id ||
          next.pluginView?.plugin !== prev.pluginView?.plugin)))) {
      const hist = [...prev.hist.slice(0, prev.hp), route(prev), route(next)];
      apply({ ...p, hist, hp: hist.length - 1 });
      return;
    }
    apply(p);
  };

  return {
  view: 'home',
  tab: 'play',
  sel: null,
  sec: 'g',

  instances: [],
  instanceListStatus: 'loading',
  instanceListError: null,
  accounts: [],
  accountListStatus: 'loading',
  accountListError: null,
  skins: {},
  config: DEFAULT_CONFIG,
  configStatus: 'loading',
  configSaveError: null,
  javas: [],
  javaListStatus: 'idle',
  javaListError: null,
  systemRamMb: 16384,
  dataRoot: '',

  running: {},
  stopping: {},
  launchSessions: {},
  live: {},
  logs: {},
  previousLogs: {},
  gameDirBusy: {},
  console: null,
  crash: null,
  versions: [],
  versionCatalog: 'idle',
  versionCatalogError: null,
  configFileBusy: null,
  loaderVersions: [],
  content: [],
  worlds: [],
  worldsLoading: true,
  worldsError: null,
  contentError: null,
  contentCounts: {},
  toast: '',
  modal: null,
  confirm: null,
  menu: false,
  appUpdate: null,
  mcVisual: null,
  pluginPanels: [],
  pluginSidebar: [],
  pluginView: null,
  pluginLogs: [],
  pluginUiTick: 0,
  themeRevision: 0,
  themeCatalogRevision: 0,
  themeOverlay: null,
  move: false,
  setMove: (v) => set({ move: v }),
  iconBust: {},

  src: 'Modrinth',
  bt: 'mod',
  bq: '',
  bl: [],
  bc: [],
  tgt: null,
  bv: '',
  bs: 'relevance',
  catalogTarget: null,
  packPct: null,
  packName: '',

  cq: '',
  flt: 'mod',

  hist: [{ view: 'home' }],
  hp: 0,
  back: () => {
    const s = get();
    if (s.hp <= 0) return;
    const hp = s.hp - 1;
    const dest = s.hist[hp];
    setSafe(dest.view === 'p' && !s.instances.some(i => i.id === dest.sel)
      ? { view: 'installs', hp } : { ...dest, hp });
  },
  forward: () => {
    const s = get();
    if (s.hp >= s.hist.length - 1) return;
    const hp = s.hp + 1;
    const dest = s.hist[hp];
    setSafe(dest.view === 'p' && !s.instances.some(i => i.id === dest.sel)
      ? { view: 'installs', hp } : { ...dest, hp });
  },

  set: setSafe,
  setConfig: (cfg) => {
    if (!markConfigEdits(cfg)) return;
    set({ config: cfg });
    void flushConfig().catch(noteSaveError);
  },
  toastMsg: (m) => {
    set({ toast: m });
    window.setTimeout(() => {
      if (get().toast === m) set({ toast: '' });
    }, 2200);
  },
  };
});

/** Обновляет конфиг в UI сразу, а на диск пишет с задержкой (для слайдеров). */
export function setConfigLive(cfg: Config): void {
  if (!markConfigEdits(cfg)) return;
  useStore.getState().set({ config: cfg });
  if (cfgTimer !== undefined) window.clearTimeout(cfgTimer);
  cfgTimer = window.setTimeout(() => {
    cfgTimer = undefined;
    void flushConfig().catch(noteSaveError);
  }, 300);
}

/** Flush every pending edit, propagating failure instead of continuing on stale state. */
export async function flushConfig(): Promise<void> {
  if (cfgTimer !== undefined) window.clearTimeout(cfgTimer);
  cfgTimer = undefined;
  while (cfgWrite || cfgDirty.size > 0) {
    if (cfgWrite) {
      await cfgWrite;
      continue;
    }
    const rev = cfgRevision;
    const fields = [...cfgDirty.keys()];
    const write = api.setConfig(useStore.getState().config, fields).then(() => {
      for (const field of fields) if ((cfgDirty.get(field) ?? Infinity) <= rev) cfgDirty.delete(field);
      if (rev === cfgRevision) useStore.getState().set({ configSaveError: null });
    }, (error) => {
      useStore.getState().set({ configSaveError: String(error) });
      throw error;
    });
    cfgWrite = write;
    try {
      await write;
    } finally {
      if (cfgWrite === write) cfgWrite = undefined;
    }
  }
}

// A form Save is a transaction, not a local-first setting toggle. Keep this
// draft out of config and cfgDirty until the native write actually succeeds.
let homeAppearanceQueue: Promise<void> = Promise.resolve();
export function saveHomeAppearance(id: string, value: HomeAppearance | null): Promise<void> {
  const operation = homeAppearanceQueue.then(async () => {
    do { await flushConfig(); } while (cfgWrite || cfgDirty.size);
    const st = useStore.getState();
    if (st.configStatus !== 'ready' || instDeletes.has(id) || !st.instances.some(p => p.id === id)) return;
    const update = (base: Config['homeProfiles']) => {
      const next = { ...base };
      if (value) next[id] = value;
      else delete next[id];
      return next;
    };
    const cfg = { ...st.config, homeProfiles: update(st.config.homeProfiles) };
    const write = api.setConfig(cfg, ['homeProfiles']).then(() => {
      const now = useStore.getState();
      lastConfigEdit.set('homeProfiles', ++cfgRevision);
      now.set({ config: { ...now.config, homeProfiles: update(now.config.homeProfiles) } });
    });
    // Share the normal write lock; a rejected form draft is reported to that
    // form alone and must not interrupt unrelated edits waiting for the lock.
    const unlock = () => { if (cfgWrite === lock) cfgWrite = undefined; };
    const lock = write.then(unlock, unlock);
    cfgWrite = lock;
    await write;
  });
  homeAppearanceQueue = operation.catch(() => {});
  return operation;
}

/** Показывает подтверждение внутри лаунчера и ждёт ответа пользователя. */
export function askConfirm(req: Omit<ConfirmReq, 'resolve'>): Promise<boolean> {
  return new Promise((resolve) => {
    const st = useStore.getState();
    st.confirm?.resolve(false);
    st.set({ confirm: { ...req, resolve } });
  });
}

/** Закрывает диалог подтверждения и отдаёт ответ. */
export function answerConfirm(ok: boolean): void {
  const st = useStore.getState();
  const req = st.confirm;
  if (!req) return;
  st.set({ confirm: null });
  req.resolve(ok);
}

/** Максимальное число хранимых строк лога на один профиль. */
const MAX_LOG_LINES = 2000;

const pendingGameLogs = new Map<string, string[]>();
let gameLogTimer: number | undefined;

/** Keep IPC bursts out of the render loop, even when the window is hidden. */
export function pushLog(id: string, line: string): void {
  let batch = pendingGameLogs.get(id);
  if (!batch) {
    batch = [];
    pendingGameLogs.set(id, batch);
  }
  batch.push(line);
  if (batch.length >= MAX_LOG_LINES) flushGameLogs();
  else gameLogTimer ??= window.setTimeout(flushGameLogs, 32);
}

export function flushGameLogs(): void {
  if (gameLogTimer !== undefined) window.clearTimeout(gameLogTimer);
  gameLogTimer = undefined;
  if (!pendingGameLogs.size) return;
  const st = useStore.getState();
  const logs = { ...st.logs };
  for (const [id, batch] of pendingGameLogs) {
    const prev = logs[id] ?? [];
    const keep = MAX_LOG_LINES - batch.length;
    logs[id] = [...prev.slice(Math.max(0, prev.length - keep)), ...batch];
  }
  pendingGameLogs.clear();
  st.set({ logs });
}

export function clearGameLog(id: string): void {
  pendingGameLogs.delete(id);
  const st = useStore.getState();
  if (st.logs[id]?.length) st.set({ logs: { ...st.logs, [id]: [] } });
}

/** Текущий выбранный профиль (или первый). */
export const curInstance = (s: StoreState): Instance | null =>
  s.instances.find((i) => i.id === s.sel) ?? s.instances[0] ?? null;

/** Активный аккаунт (или первый). */
export const curAccount = (s: StoreState): Account | null =>
  s.accounts.find((a) => a.id === s.config.activeAccount) ?? null;

export const activeThemeOverlay = (s: StoreState) => s.config.experimentalThemes && s.config.themeEngine && s.config.themePack
  && s.themeOverlay?.id === s.config.themePack ? s.themeOverlay : null;
export const effectiveStyle = (s: StoreState) =>
  activeThemeOverlay(s) ? 'custom' : visibleStyle(s.config.style, s.config.experimentalThemes);
export const effectiveDark = (s: StoreState) =>
  activeThemeOverlay(s)?.dark ?? (isSignatureStyle(effectiveStyle(s)) || s.config.dark);
export const effectiveCustom = (s: StoreState) => activeThemeOverlay(s)?.custom ?? s.config.custom;

/** Theme used for launcher art and icons, including the selected package. */
export function useArtTheme(): ArtTheme {
  const style = useStore(effectiveStyle);
  const dark = useStore(effectiveDark);
  const accent = useStore((s) => s.config.accent);
  const custom = useStore(effectiveCustom);
  return useMemo<ArtTheme>(
    () => ({ style: normStyle(style), dark, accent, custom }),
    [style, dark, accent, custom],
  );
}

const instTimers = new Map<string, number>();
const instDirty = new Map<string, InstancePatch>();
const instInFlight = new Map<string, InstancePatch>();
const instWrites = new Map<string, Promise<void>>();
const instDeletes = new Map<string, Promise<void>>();

function clearInstanceTimer(id: string) {
  const timer = instTimers.get(id);
  if (timer !== undefined) window.clearTimeout(timer);
  instTimers.delete(id);
}

export function hasPendingInstanceWrites(id: string): boolean {
  return instDirty.has(id) || instWrites.has(id) || instDeletes.has(id);
}

/** Serial per-profile, field-scoped writes. Failed patches remain retryable. */
export async function flushInstance(id: string): Promise<void> {
  clearInstanceTimer(id);
  for (;;) {
    const deleting = instDeletes.get(id);
    if (deleting) { await deleting.catch(() => {}); continue; }
    const active = instWrites.get(id);
    if (active) {
      await active;
      continue;
    }
    const patch = instDirty.get(id);
    if (!patch) return;
    if (!useStore.getState().instances.some((i) => i.id === id)) {
      instDirty.delete(id);
      return;
    }
    instDirty.delete(id);
    instInFlight.set(id, patch);
    const write = api.updateInstance(id, patch);
    instWrites.set(id, write);
    try {
      await write;
    } catch (error) {
      instDirty.set(id, { ...patch, ...instDirty.get(id) });
      throw error;
    } finally {
      if (instWrites.get(id) === write) {
        instWrites.delete(id);
        instInFlight.delete(id);
      }
    }
  }
}

/** Awaited from the close button and backend exit handshake, not just pagehide. */
export async function flushPendingSaves(): Promise<void> {
  const profiles = new Set([...instDirty.keys(), ...instWrites.keys(), ...instDeletes.keys()]);
  // An import can still reassert edits made while its IPC was pending.
  // Don't acknowledge a real exit until the merged configuration is durable.
  await Promise.all([importQueue.then(flushConfig), flushAccountWrites(), ...Array.from(profiles, flushInstance)]);
}

export function saveInstance(id: string, patch: InstancePatch): void {
  const st = useStore.getState();
  if (!st.instances.some((i) => i.id === id)) return;
  st.set({ instances: st.instances.map((i) => (i.id === id ? { ...i, ...patch } : i)) });
  instDirty.set(id, { ...instDirty.get(id), ...patch });
  retryInstanceSave(id);
}

function retryInstanceSave(id: string) {
  clearInstanceTimer(id);
  if (instDeletes.has(id)) return;
  instTimers.set(id, window.setTimeout(() => {
    instTimers.delete(id);
    void flushInstance(id).catch(noteSaveError);
  }, 300));
}

/** Discard pending edits only when deleting this profile actually succeeded. */
export function deleteSavedInstance(id: string, leaveDeletedProfile = false): Promise<void> {
  const active = instDeletes.get(id);
  if (active) return active;
  clearInstanceTimer(id);
  const deleting = Promise.resolve().then(async () => {
    // Let an existing IPC write settle. A failed write must not prevent deletion,
    // but its patch remains queued in case the deletion also fails.
    await instWrites.get(id)?.catch(() => {});
    await homeAppearanceQueue; // A submitted look cannot repopulate a deleted profile.
    const cleanupNotice = await api.deleteInstance(id);
    instDirty.delete(id);
    const st = useStore.getState();
    if (cleanupNotice) st.toastMsg(cleanupNotice);
    const instances = st.instances.filter(i => i.id !== id);
    st.set({ instances, sel: st.sel === id ? instances[0]?.id ?? null : st.sel,
      ...(leaveDeletedProfile && st.view === 'p' && st.sel === id ? { view: 'home', tab: 'play', sec: 'g' } as const : {}) });
    // Clear only the deleted master, not a different one picked while the delete was pending.
    const current = useStore.getState();
    const patch: Partial<Config> = {};
    if (current.config.sync?.master === id) patch.sync = { master: '', keys: [], serversDat: false };
    if (Object.prototype.hasOwnProperty.call(current.config.homeProfiles ?? {}, id)) {
      patch.homeProfiles = { ...current.config.homeProfiles };
      delete patch.homeProfiles[id];
    }
    if (Object.keys(patch).length) current.setConfig({ ...current.config, ...patch });
  }).finally(() => {
    instDeletes.delete(id);
    if (instDirty.has(id)) retryInstanceSave(id);
  });
  instDeletes.set(id, deleting);
  return deleting;
}

function withPendingInstanceEdits(next: Instance): Instance {
  return { ...next, ...instInFlight.get(next.id), ...instDirty.get(next.id) };
}

/** A successful import already returns the committed record; no second disk read
 * is part of that transaction. Only replace this ID, never unrelated edits. */
export function publishImportedInstance(inst: Instance, select: 'sel' | 'tgt' | null) {
  const st = useStore.getState();
  const next = withPendingInstanceEdits(inst);
  const instances = st.instances.some(i => i.id === inst.id)
    ? st.instances.map(i => i.id === inst.id ? next : i) : [...st.instances, next];
  st.set(select ? { instances, [select]: inst.id } : { instances });
}

let catalogFlight: Promise<void> | null = null;
/** Startup and retry share one catalogue read; a failed refresh never drops usable local versions. */
export function refreshVersionCatalog(): Promise<void> {
  if (catalogFlight) return catalogFlight;
  const before = useStore.getState().versions;
  useStore.getState().set({ versionCatalog: 'loading', versionCatalogError: null });
  catalogFlight = api.listMcVersions().then(list => {
    const st = useStore.getState();
    const localNow = st.versions.filter(v => v.kind === 'custom');
    const beforeIds = new Set(before.filter(v => v.kind === 'custom').map(v => v.id));
    const currentIds = new Set(localNow.map(v => v.id));
    const received = new Set(list.map(v => v.id));
    const versions = [
      ...localNow.filter(v => !beforeIds.has(v.id) && !received.has(v.id)),
      ...list.filter(v => v.kind !== 'custom' || !beforeIds.has(v.id) || currentIds.has(v.id)),
    ];
    st.set({ versions, versionCatalog: 'ready' });
  }).catch((e) => {
    useStore.getState().set({ versionCatalog: 'error', versionCatalogError: String(e) });
  }).finally(() => { catalogFlight = null; });
  return catalogFlight;
}

/** The first screen that needs version options starts the shared catalogue read. */
export function useVersionCatalog(needed = true): void {
  useEffect(() => {
    if (needed && useStore.getState().versionCatalog === 'idle') void refreshVersionCatalog();
  }, [needed]);
}

let instancesRead = 0;
/** A list captured before an import/delete/edit must not undo the later mutation. */
export async function refreshInstances(current: () => boolean = () => true) {
  const generation = ++instancesRead;
  const before = new Map(useStore.getState().instances.map(i => [i.id, i]));
  const isCurrent = () => generation === instancesRead && current();
  useStore.getState().set({ instanceListStatus: 'loading', instanceListError: null });
  let list: Instance[];
  try {
    list = await api.listInstances();
  } catch (error) {
    if (!isCurrent()) return;
    useStore.getState().set({ instanceListStatus: 'error', instanceListError: String(error) });
    throw error;
  }
  if (!isCurrent()) return;
  const st = useStore.getState();
  const live = new Map(st.instances.map(i => [i.id, i]));
  const instances = list.filter(i => !before.has(i.id) || live.has(i.id)).map(i => {
    const changed = live.get(i.id);
    return changed && changed !== before.get(i.id) ? changed : withPendingInstanceEdits(i);
  });
  const seen = new Set(instances.map(i => i.id));
  for (const i of st.instances) if (i !== before.get(i.id) && !seen.has(i.id)) instances.push(i);
  st.set({ instances, instanceListStatus: 'ready', instanceListError: null,
    sel: instances.some(i => i.id === st.sel) ? st.sel : instances[0]?.id ?? null });
}

let javaRead = 0;
/** All Java list readers share a revision; an older scan cannot replace a post-install scan. */
export async function refreshInstalledJava(): Promise<JavaInstall[] | null> {
  const request = ++javaRead;
  const isCurrent = () => request === javaRead;
  useStore.getState().set({ javaListStatus: 'loading', javaListError: null });
  try {
    const javas = await api.detectJavas();
    if (!isCurrent()) return null;
    useStore.getState().set({ javas, javaListStatus: 'ready', javaListError: null });
    return javas;
  } catch (error) {
    if (!isCurrent()) return null;
    useStore.getState().set({ javaListStatus: 'error', javaListError: String(error) });
    throw error;
  }
}

/** Discover Java on the first Java screen. Explicit scans and installs can refresh it. */
export function useInstalledJava(needed = true): void {
  useEffect(() => {
    if (needed && useStore.getState().javaListStatus === 'idle') {
      void refreshInstalledJava().catch(() => { /* The Java screen displays the read error. */ });
    }
  }, [needed]);
}

/** An icon IPC returns an entire profile captured earlier. It owns only the image. */
export function applyInstanceIcon(result: Pick<Instance, 'id' | 'icon'>): void {
  const st = useStore.getState();
  const current = st.instances.find(i => i.id === result.id);
  if (current) applyInstance({ ...current, icon: result.icon });
}

/** Serialize folder pick/reset per profile, including an open file chooser.
 * The native reply owns only gameDir, not any other (even already saved) edits. */
export async function changeInstanceGameDir(id: string, operation: () => Promise<Instance | null>): Promise<boolean> {
  const st = useStore.getState();
  if (st.gameDirBusy[id]) return false;
  st.set({ gameDirBusy: { ...st.gameDirBusy, [id]: true } });
  try {
    const result = await operation();
    if (!result) return false;
    const current = useStore.getState();
    if (!current.instances.some(i => i.id === id)) return false;
    current.set({
      instances: current.instances.map(i => i.id === id ? { ...i, gameDir: result.gameDir } : i),
    });
    return true;
  } finally {
    const current = useStore.getState();
    const gameDirBusy = { ...current.gameDirBusy };
    delete gameDirBusy[id];
    current.set({ gameDirBusy });
  }
}

/** Reflect backend metadata without discarding still-pending local edits. */
export function applyInstance(next: Instance): void {
  const st = useStore.getState();
  const merged = withPendingInstanceEdits(next);
  st.set({
    instances: st.instances.map((i) => (i.id === next.id ? merged : i)),
    iconBust: { ...st.iconBust, [next.id]: (st.iconBust[next.id] ?? 0) + 1 },
  });
}

/** Абсолютный путь к файлу иконки профиля, пригодный для <img>. */
export function iconUrl(root: string, id: string, file: string | null, bust?: number): string | null {
  if (!file || !root) return null;
  const sep = root.includes('\\') ? '\\' : '/';
  const url = convertFileSrc(root + sep + 'instances' + sep + id + sep + file);
  return bust ? `${url}?v=${bust}` : url;
}

/** Перечитывает контент и миры профиля в состояние. */
export async function loadProfileContent(id: string): Promise<void> {
  const selected = curInstance(useStore.getState())?.id === id;
  const request = selected ? ++profileRequest : 0;
  const current = () => selected && request === profileRequest && curInstance(useStore.getState())?.id === id;
  if (current()) useStore.getState().set({ worldsLoading: true, worldsError: null, contentError: null });

  // Independent reads. Publish each result as soon as it arrives, even if its sibling fails.
  await Promise.all([
    api.listContent(id).then((content) => {
      const st = useStore.getState();
      if (!st.instances.some(i => i.id === id) || (selected && !current())) return;
      const contentCounts = { ...st.contentCounts, [id]: content.length };
      st.set(current() ? { content, contentCounts, contentError: null } : { contentCounts });
    }, (e: unknown) => {
      if (current()) useStore.getState().set({ content: [], contentError: String(e) });
    }),
    api.listWorlds(id).then((worlds) => {
      if (current()) useStore.getState().set({ worlds, worldsLoading: false, worldsError: null });
    }, (e: unknown) => {
      if (current()) useStore.getState().set({ worlds: [], worldsLoading: false, worldsError: String(e) });
    }),
  ]);
}

/** Профили с учётом настройки «Скрывать пустые профили» (ТЗ §12-b). */
export const visibleInstances = (instances: Instance[], hideEmpty: boolean, contentCounts: Record<string, number>): Instance[] =>
  hideEmpty ? instances.filter(i => contentCounts[i.id] !== 0 || i.playtimeSec > 0) : instances;

/** Считает контент всех профилей — нужно фильтру `hide_empty`. */
let countsGeneration = 0;
export async function loadContentCounts(): Promise<void> {
  const generation = ++countsGeneration;
  const list = useStore.getState().instances;
  const pairs = await Promise.all(
    list.map(async (i): Promise<[string, number | undefined]> => {
      try {
        const items = await api.listContent(i.id);
        return [i.id, items.length];
      } catch {
        return [i.id, undefined];
      }
    }),
  );
  if (generation !== countsGeneration || list !== useStore.getState().instances) return;
  useStore.getState().set({ contentCounts: Object.fromEntries(pairs.filter((p): p is [string, number] => p[1] !== undefined)) });
}

/** Загружает скины аккаунтов для аватаров (ответы кэширует бэкенд). */
let skinsGeneration = 0;
export async function loadSkins(list: Account[]): Promise<void> {
  const generation = ++skinsGeneration;
  const pairs = await Promise.all(
    list.map(async (a): Promise<[string, Skin | null]> => {
      try {
        return [a.id, await api.accountSkin(a.id)];
      } catch {
        return [a.id, null];
      }
    }),
  );
  if (generation === skinsGeneration && list === useStore.getState().accounts) useStore.getState().set({ skins: Object.fromEntries(pairs) });
}
