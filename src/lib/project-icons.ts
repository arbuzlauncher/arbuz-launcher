import { useEffect, useState } from 'react';
import { api } from './api';

// Only mounted Modrinth rows without local artwork subscribe. The content
// scan, search results and conflict analysis never wait on this queue.
const BATCH = 100;
const MAX_ACTIVE = 2;
const CACHE_LIMIT = 1024;
const cache = new Map<string, { url: string; expires: number }>();
const listeners = new Map<string, Set<(url: string) => void>>();
const queued = new Set<string>();
let active = 0;

async function fetchIcons(ids: string[]) {
  active++;
  try {
    const icons = await api.contentProjectIcons(ids);
    for (const id of ids) {
      const url = icons?.[id];
      if (typeof url !== 'string' || !url) continue;
      if (cache.size >= CACHE_LIMIT) cache.delete(cache.keys().next().value!);
      cache.set(id, { url, expires: Date.now() + 15 * 60_000 });
      for (const notify of listeners.get(id) ?? []) notify(url);
    }
  } catch {
    // Keep the initial as a usable offline fallback. A later mount can retry.
  } finally {
    for (const id of ids) listeners.delete(id);
    active--;
    drain();
  }
}

function drain() {
  while (queued.size && active < MAX_ACTIVE) {
    const ids: string[] = [];
    for (const id of queued) {
      queued.delete(id);
      ids.push(id);
      if (ids.length === BATCH) break;
    }
    void fetchIcons(ids);
  }
}

export function useProjectIcon(id: string | null) {
  const [icon, setIcon] = useState<{ id: string; url: string }>();
  useEffect(() => {
    if (!id) return;
    const saved = cache.get(id);
    if (saved && saved.expires > Date.now()) {
      setIcon({ id, url: saved.url });
      return;
    }
    cache.delete(id);
    let subscribers = listeners.get(id);
    if (!subscribers) {
      subscribers = new Set();
      listeners.set(id, subscribers);
      queued.add(id);
      if (queued.size === 1) queueMicrotask(drain);
    }
    const notify = (url: string) => setIcon({ id, url });
    subscribers.add(notify);
    return () => {
      subscribers.delete(notify);
      if (!subscribers.size && listeners.get(id) === subscribers && queued.delete(id)) listeners.delete(id);
    };
  }, [id]);
  return icon && icon.id === id ? icon.url : undefined;
}
