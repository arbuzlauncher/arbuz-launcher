import { api, type PluginLogEntry } from './api';
import { useStore } from '../store';

let registryRevision = 0;

export function resetPluginRegistry() {
  ++registryRevision;
  const st = useStore.getState();
  st.set({ pluginPanels: [], pluginSidebar: [], pluginView: null,
    view: st.view === 'plugin' ? 'app' : st.view });
}

/** Startup, registration and reload all share this ordering. */
export async function refreshPluginRegistry({ preserveOpenPanel = false } = {}): Promise<void> {
  const request = ++registryRevision;
  const current = () => {
    const st = useStore.getState();
    return request === registryRevision && st.config.pluginsEnabled ? st : null;
  };
  if (!current()) return;
  await Promise.allSettled([
    api.pluginPanels().then((pluginPanels) => {
      const st = current();
      st?.set({ pluginPanels, pluginUiTick: st.pluginUiTick + 1 });
    }),
    api.pluginSidebar().then((pluginSidebar) => {
      const st = current();
      if (!st) return;
      const selected = st.pluginView;
      const match = selected
        ? pluginSidebar.find((item) => item.plugin === selected.plugin && item.id === selected.id) ?? null
        : null;
      // Startup polls discover new registrations without restarting the
      // iframe of an unchanged panel the user has already opened.
      const unchanged = preserveOpenPanel && selected && match
        && selected.panel === match.panel && selected.title === match.title
        && selected.description === match.description && selected.icon === match.icon
        && selected.badge === match.badge && selected.order === match.order;
      const pluginView = unchanged ? selected : match;
      st.set({
        pluginSidebar,
        pluginView,
        view: st.view === 'plugin' && !pluginView ? 'app' : st.view,
        pluginUiTick: st.pluginUiTick + 1,
      });
    }),
  ]);
}

let readRevision = 0;
let logEventRevision = 0;
let clearThrough = 0;
let pendingClear: Promise<void> | null = null;
const MAX_LOGS = 500;

function publishLogs(entries: PluginLogEntry[]) {
  // Native IDs distinguish identical messages at the same clock tick. The
  // fallback keeps old IPC/mocks usable without inventing timestamps or IDs.
  const untagged: PluginLogEntry[] = [];
  const tagged = new Map<number, PluginLogEntry>();
  for (const entry of entries) {
    if (entry.seq === undefined) untagged.push(entry);
    else if (entry.seq > clearThrough) tagged.set(entry.seq, entry);
  }
  useStore.getState().set({
    pluginLogs: [...untagged, ...[...tagged.values()].sort((a, b) => a.seq! - b.seq!)].slice(-MAX_LOGS),
  });
}

export function receivePluginLog(entry: PluginLogEntry) {
  ++logEventRevision;
  publishLogs([...useStore.getState().pluginLogs, entry]);
}

export async function refreshPluginLogs(): Promise<void> {
  if (pendingClear) {
    // Do not sample a pre-clear snapshot even if a refresh is queued by an
    // automatic startup timer or a settings remount.
    await pendingClear.catch(() => {});
  }
  const request = ++readRevision;
  const eventBefore = logEventRevision;
  const snapshot = await api.pluginLogs();
  if (request !== readRevision || pendingClear) return;
  const current = useStore.getState().pluginLogs;
  if (logEventRevision !== eventBefore && [...snapshot, ...current].some((entry) => entry.seq === undefined)) {
    // Without a native boundary it is safer to keep the live view during a
    // concurrent event; the next idle refresh can reconcile the old snapshot.
    return;
  }
  const newestSnapshot = snapshot.reduce((max, entry) => Math.max(max, entry.seq ?? 0), clearThrough);
  publishLogs([...snapshot, ...current.filter((entry) => (entry.seq ?? 0) > newestSnapshot)]);
}

export function clearPluginLogs(): Promise<void> {
  if (pendingClear) return pendingClear;
  ++readRevision;
  const operation = api.pluginLogsClear().then((through) => {
    if (typeof through === 'number') clearThrough = Math.max(clearThrough, through);
    // Keep entries emitted after native clear even if they arrive before the
    // IPC acknowledgement; drop delayed entries from before the boundary.
    publishLogs(useStore.getState().pluginLogs.filter((entry) => (entry.seq ?? 0) > clearThrough));
  });
  pendingClear = operation;
  const release = () => { if (pendingClear === operation) pendingClear = null; };
  void operation.then(release, release);
  return operation;
}
