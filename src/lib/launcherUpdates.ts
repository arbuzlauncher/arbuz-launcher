import { api, type LauncherUpdate } from './api';
import { useStore } from '../store';

// Startup and Settings must agree on which result can own the shared dialog.
let revision = 0;
let manuallyChecked = false;
let applying = false;

export async function refreshLauncherUpdate(source: 'startup' | 'manual', alive = () => true) {
  if (applying || (source === 'startup' && manuallyChecked)) return 'superseded';
  if (source === 'manual') manuallyChecked = true;
  const mine = ++revision;
  const current = () => revision === mine && !applying && alive();
  try {
    const update = await api.checkLauncherUpdate();
    if (!current()) return 'superseded';
    useStore.getState().set({ appUpdate: update });
    return update ? 'available' : 'current';
  } catch (error) {
    if (!current()) return 'superseded';
    throw error;
  }
}

export function reserveLauncherUpdate(update: LauncherUpdate) {
  if (applying || useStore.getState().appUpdate !== update) return null;
  applying = true;
  ++revision;
  let released = false;
  return () => { if (!released) { released = true; applying = false; } };
}
