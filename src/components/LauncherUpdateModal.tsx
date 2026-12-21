// Окно обновления лаунчера: скачивает обновление само и перезапускает лаунчер.
import { useEffect, useRef, useState } from 'react';
import { openUrl } from '@tauri-apps/plugin-opener';
import { api } from '../lib/api';
import { onProgress } from '../lib/events';
import { useT } from '../lib/i18n';
import { Markdown } from '../lib/markdown';
import { useDialogFocus } from '../lib/dialog-focus';
import { refreshLauncherUpdate, reserveLauncherUpdate } from '../lib/launcherUpdates';
import { flushPendingSaves, useStore } from '../store';

export function LauncherUpdateModal() {
  const upd = useStore((s) => s.appUpdate);
  const t = useT();
  const [busy, setBusy] = useState(false);
  const [pct, setPct] = useState(0);
  const panel = useRef<HTMLDivElement>(null);

  const [previousError, setPreviousError] = useState<string | null>(null);
  const gameActive = useStore(s => s.instances.some(i => s.running[i.id] !== undefined || s.live[i.id]));
  useEffect(() => {
    let alive = true;
    void api.launcherUpdateError().then(reason => {
      if (alive && typeof reason === 'string' && reason.trim()) setPreviousError(reason);
    }).catch(() => {});
    return () => { alive = false; };
  }, []);

  useEffect(() => {
    let un: (() => void) | null = null;
    let dead = false;
    void onProgress((p) => {
      if (!dead && p.id === 'launcher-update') setPct(p.pct);
    }).then((f) => {
      if (dead) f();
      else un = f;
    });
    return () => {
      dead = true;
      un?.();
    };
  }, []);

  const close = () => {
    if (busy) return;
    if (previousError) {
      void api.launcherUpdateDismissError().then(() => setPreviousError(null))
        .catch(e => useStore.getState().toastMsg(String(e)));
      return;
    }
    useStore.getState().set({ appUpdate: null });
  };
  useDialogFocus(panel, Boolean(upd || previousError), close, '#sb button');
  const open = (url: string) => {
    if (!url) return;
    void openUrl(url).catch((e) => useStore.getState().toastMsg(String(e)));
  };

  if (previousError) return (
    <div className="ov">
      <div className="mod" ref={panel} tabIndex={-1} role="dialog" aria-modal="true" aria-labelledby="apply-error-title">
        <h3 id="apply-error-title">{t('Не удалось установить обновление')}</h3>
        <p>{previousError}</p>
        <div className="row g8">
          <button className="btn sm" onClick={() => open('https://github.com/arbuzlauncher/arbuz-launcher/releases')}>{t('Скачать вручную')}</button>
          <button className="btn sm" data-dialog-initial onClick={close}>{t('Закрыть')}</button>
        </div>
      </div>
    </div>
  );
  if (!upd) return null;

  const install = async () => {
    if (!upd.autoInstall || gameActive || busy) return;
    const release = reserveLauncherUpdate(upd);
    if (!release) return;
    let handedOff = false;
    setBusy(true);
    setPct(0);
    try {
      const path = await api.launcherUpdateDownload(upd.version, upd.download);
      if (path === null) {
        // Metadata changed; keep no stale install button while looking again.
        useStore.getState().set({ appUpdate: null });
        release();
        if (await refreshLauncherUpdate('manual') === 'current') {
          useStore.getState().toastMsg(t('У вас последняя версия лаунчера.'));
        }
        return;
      }
      setPct(100);
      // На Windows лаунчер завершится и заменит себя; на Linux AppImage —
      // перезапустится. Если платформа не умеет — покажем ошибку.
      await flushPendingSaves();
      await api.launcherUpdateInstall(path);
      handedOff = true;
    } catch (e) {
      useStore.getState().toastMsg(String(e));
    } finally {
      if (!handedOff) { release(); setBusy(false); }
    }
  };

  return (
    <div
      className="ov"
      onClick={(e) => {
        if (e.target === e.currentTarget) close();
      }}
    >
      <div className="mod" ref={panel} tabIndex={-1} role="dialog" aria-modal="true" aria-labelledby="launcher-update-title">
        <div className="r">
          <div className="con-h">
            <b id="launcher-update-title" style={{ flex: 1, fontWeight: 600 }}>{t('Обновление лаунчера')}</b>
            <button className="btn sm" data-dialog-initial onClick={close} disabled={busy}>
              {t('Закрыть')}
            </button>
          </div>
          <p className="hint" style={{ marginBottom: 10 }}>
            {t('Доступна версия {v}, у вас {c}.', { v: upd.version, c: upd.current })}
          </p>
          {upd.manualInstallReason && (
            <p className="hint" style={{ marginBottom: 10 }}>
              {upd.manualInstallReason === 'elevated'
                ? t('Скачайте установщик и запустите его от имени администратора.')
                : upd.manualInstallReason === 'readOnly'
                  ? t('Для замены AppImage нет доступа к папке. Обновите файл вручную.')
                : upd.manualInstallReason === 'imagePath'
                  ? t('Не удалось определить путь к запущенному AppImage. Обновите файл вручную.')
                : upd.manualInstallReason === 'noAsset'
                  ? t('В этом релизе нет файла для вашей установки.')
                : upd.manualInstallReason === 'portable'
                  ? t('Распакуйте новую версию целиком: одного EXE недостаточно.')
                  : t('Для этой версии доступна только ручная установка.')}
            </p>
          )}
          {gameActive && upd.autoInstall && <p className="hint">{t('Закройте Minecraft перед обновлением лаунчера.')}</p>}
          {upd.notes && (
            <div className="pk-log">
              <Markdown text={upd.notes} />
            </div>
          )}
          {busy && (
            <div style={{ marginTop: 12 }}>
              <div className="hint">{t('Скачивание обновления… {p}%', { p: Math.round(pct) })}</div>
              <div className="upd-bar">
                <i style={{ width: `${Math.max(2, pct)}%` }} />
              </div>
            </div>
          )}
          <div className="row g8" style={{ marginTop: 14, justifyContent: 'flex-end' }}>
            {upd.page && (
              <button className="btn sm" onClick={() => open(upd.page)} disabled={busy}>
                {t('Что нового')}
              </button>
            )}
            {upd.download && <button className="btn sm" onClick={() => open(upd.download)} disabled={busy}>
              {t('Скачать вручную')}
            </button>}
            {upd.autoInstall && <button className="btn pr" onClick={() => void install()} disabled={busy || gameActive}>
              {busy ? t('Устанавливаем…') : t('Обновить и перезапустить')}
            </button>}
          </div>
        </div>
      </div>
    </div>
  );
}
