import { queueAccountWrite } from './accountWrites';
import { api } from './api';
import { flushConfig, refreshConfig, useStore } from '../store';

// Multiple providers can finish around the same time. Only publish a list
// based on the latest login, and never resurrect a concurrently removed row.
let listRevision = 0;
export async function refreshSavedAccounts(current: () => boolean = () => true): Promise<void> {
  const request = ++listRevision;
  if (!current()) return;
  useStore.getState().set({ accountListStatus: 'loading', accountListError: null });
  try {
    while (request === listRevision && current()) {
      const before = useStore.getState().accounts;
      const accounts = await api.listAccounts();
      if (request !== listRevision || !current()) return;
      if (useStore.getState().accounts !== before) continue;
      useStore.getState().set({ accounts, accountListStatus: 'ready', accountListError: null });
      return;
    }
  } catch (error) {
    if (request !== listRevision || !current()) return;
    // Keep the last known rows visible; an error is never evidence of an empty list.
    useStore.getState().set({ accountListStatus: 'error', accountListError: String(error) });
    throw error;
  }
}

// Serialize explicit selections; a delayed provider result must never select
// an account on its own or finish after a more recent user choice.
let sequence = 0;
export function selectAccount(id: string, current: () => boolean = () => true): Promise<boolean> {
  const request = ++sequence;
  return queueAccountWrite(async () => {
    await flushConfig();
    if (request !== sequence || !current()) return false;
    await api.setActiveAccount(id);
    // A newer intent can still fail. Always mirror this committed write;
    // the request ticket only controls the caller's follow-up UI.
    const st = useStore.getState();
    st.set({ config: { ...st.config, activeAccount: id } });
    return request === sequence && current();
  });
}

export async function removeSavedAccount(id: string): Promise<void> {
  await queueAccountWrite(async () => {
    await flushConfig();
    const activeAccount = await api.removeAccount(id);
    const st = useStore.getState();
    st.set({ accounts: st.accounts.filter((a) => a.id !== id), config: { ...st.config, activeAccount } });
  }).catch(async (error) => {
    // A rare failed rollback may have retained a valid fallback selection.
    await Promise.allSettled([refreshConfig(), refreshSavedAccounts()]);
    throw error;
  });
  // Never hold the write queue across a list read. A new login can select
  // immediately, and the shared refresh ticket discards obsolete lists.
  await refreshSavedAccounts();
}
