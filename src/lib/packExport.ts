// Экспорт сборки в один из трёх форматов. Общий код для «Сборки» профиля
// и меню «Экспорт…» на экране «Установки».
import { save } from '@tauri-apps/plugin-dialog';
import { useSyncExternalStore } from 'react';
import { t } from './i18n';
import { api, type Instance, type PackExport, type PackManifest } from './api';

export type PackFormat = 'mrpack' | 'zip' | 'mmc';

const EXT: Record<PackFormat, string> = { mrpack: 'mrpack', zip: 'zip', mmc: 'zip' };

/** Имя файла по умолчанию: без символов, запрещённых в путях. */
function fileName(name: string, version: string, format: PackFormat): string {
  const component = (input: string) => input.replace(/[\\/:*?"<>|\x00-\x1f]+/g, '_').trim();
  const base = Array.from(component(name)).slice(0, 60).join('') || 'pack';
  const suffix = format === 'mmc' ? '-mmc' : '';
  return `${base}-${component(version) || '1.0.0'}${suffix}.${EXT[format]}`;
}

// Lives beyond an editor's component lifetime: switching to Installations
// during a native config write cannot let that screen race the same files.
const activeFileOps = new Set<string>();
const fileOpListeners = new Set<() => void>();
const notifyFileOps = () => fileOpListeners.forEach(fn => fn());
const subscribeFileOps = (fn: () => void) => {
  fileOpListeners.add(fn);
  return () => { fileOpListeners.delete(fn); };
};
export const packFilesBusy = (id: string) => activeFileOps.has(id);
export function usePackFilesBusy(id: string) {
  return useSyncExternalStore(subscribeFileOps, () => packFilesBusy(id));
}
export async function withPackFiles<T>(id: string, operation: () => Promise<T>): Promise<T> {
  if (activeFileOps.has(id)) throw new Error(t('Дождитесь завершения операции с файлами сборки.'));
  activeFileOps.add(id);
  notifyFileOps();
  try {
    return await operation();
  } finally {
    activeFileOps.delete(id);
    notifyFileOps();
  }
}

/** Спрашивает путь и экспортирует. `null` — пользователь отменил. */
export async function exportPackAs(
  inst: Instance,
  format: PackFormat,
  opts: { manifest?: PackManifest; dir?: string } = {},
): Promise<PackExport | null> {
  return withPackFiles(inst.id, async () => {
    // One saved, normalized snapshot for both the dialog and the archive, even
    // if another editor saves the profile while the native file chooser is open.
    const manifest = opts.manifest ?? (await api.packInfo(inst.id)).manifest;
    const file = fileName(manifest.name, manifest.version, format);
    const dir = opts.dir?.replace(/[\\/]+$/, '');
    // В Windows данные лежат на диске C:, на Unix — с прямыми слэшами.
    const sep = dir ? (dir.includes('\\') ? '\\' : '/') : '';
    const dest = await save({
      defaultPath: `${dir ?? ''}${sep}${file}`,
      filters: [
        {
          name: format === 'mrpack' ? 'Modrinth pack' : 'ZIP',
          extensions: [EXT[format]],
        },
      ],
    });
    if (!dest) return null;
    return api.exportPack(inst.id, dest, format, manifest);
  });
}
