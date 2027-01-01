// Маленькое окно создания профиля: имя и выбор версии (релиз/снапшот/любая).
import { useShallow } from 'zustand/react/shallow';
import { useRef, useState } from 'react';
import { useDialogFocus } from '../lib/dialog-focus';
import { createPortal } from 'react-dom';
import { api } from '../lib/api';
import { BUILTIN_ICONS } from '../lib/builtin';
import { useT } from '../lib/i18n';
import { VERSION_GROUPS } from '../lib/versions';
import { useVersionCatalog, refreshVersionCatalog, saveInstance, useStore } from '../store';

export function NewProfileModal({ open, onClose }: { open: boolean; onClose: () => void }) {
  const t = useT();
  const s = useStore(useShallow(s => ({
    instances: s.instances,
    versionCatalog: s.versionCatalog,
    versionCatalogError: s.versionCatalogError,
    versions: s.versions,
  })));
  useVersionCatalog(open);
  const [name, setName] = useState('');
  const [version, setVersion] = useState('');
  const [busy, setBusy] = useState(false);

  const pending = useRef(false);
  const dialog = useRef<HTMLDivElement>(null);
  const dismiss = () => { if (!pending.current) onClose(); };
  useDialogFocus(dialog, open, dismiss);
  if (!open) return null;

  const latestRelease = s.versions.find((v) => v.kind === 'release')?.id ?? '';
  const latestSnapshot = s.versions.find((v) => v.kind === 'snapshot')?.id ?? '';
  const picked = version || latestRelease || s.versions[0]?.id || '';
  const available = !!picked && s.versions.some(v => v.id === picked);
  const canCreate = available && s.versionCatalog !== 'loading';

  const create = async () => {
    if (pending.current || !canCreate) return;
    pending.current = true;
    setBusy(true);
    try {
      const nm = name.trim() || t('Новый профиль {n}', { n: s.instances.length + 1 });
      const inst = await api.createInstance(nm, picked, 'vanilla');
      const preset = BUILTIN_ICONS.length
        ? BUILTIN_ICONS[Math.floor(Math.random() * BUILTIN_ICONS.length)].id
        : null;
      const st = useStore.getState();
      st.set({ instances: [...st.instances, inst], sel: inst.id });
      saveInstance(inst.id, { iconPreset: preset });
      setName('');
      setVersion('');
      onClose();
    } catch (e) {
      useStore.getState().toastMsg(String(e));
    } finally {
      pending.current = false;
      setBusy(false);
    }
  };

  return createPortal(
    <div
      className="ov"
      onClick={(e) => {
        if (e.target === e.currentTarget) dismiss();
      }}
    >
      <div ref={dialog} role="dialog" aria-modal="true" aria-label={t('Новый профиль')} aria-busy={busy} tabIndex={-1} className="mod np-mod">
        <div className="r">
          <h2>{t('Новый профиль')}</h2>

          <label className="l">{t('Название')}</label>
          <input
            disabled={busy}
            type="text"
            value={name}
            onChange={(e) => setName(e.target.value)}
            placeholder={t('Новый профиль {n}', { n: s.instances.length + 1 })}
          />

          <label className="l">{t('Версия игры')}</label>
          <div className="np-quick">
            <button
              type="button"
              disabled={busy || !latestRelease}
              className={'np-card' + (latestRelease && picked === latestRelease ? ' on' : '')}
              onClick={() => setVersion(latestRelease)}
            >
              <b>{t('Последняя версия')}</b>
              <span className="hint">{latestRelease}</span>
            </button>
            <button
              type="button"
              disabled={busy || !latestSnapshot}
              className={'np-card' + (latestSnapshot && picked === latestSnapshot ? ' on' : '')}
              onClick={() => setVersion(latestSnapshot)}
            >
              <b>{t('Последний снапшот')}</b>
              <span className="hint">{latestSnapshot}</span>
            </button>
          </div>

          {s.versionCatalog === 'loading' && <p role="status" className="hint">{t('Загрузка версий…')}</p>}
          {(s.versionCatalog === 'error' || (s.versionCatalog === 'ready' && !s.versions.length)) && (
            <div className="row g8">
              <span role="alert">{s.versionCatalogError ?? t('Список версий пуст')}</span>
              <button type="button" className="btn sm" disabled={busy} onClick={() => void refreshVersionCatalog()}>{t('Повторить')}</button>
            </div>
          )}
          {s.versionCatalog === 'ready' && s.versions.length > 0 && (
            <div className="row g8">
              {!latestRelease && <span className="hint">{t('Официальные версии пока недоступны')}</span>}
              <button type="button" className="btn sm" disabled={busy} onClick={() => {
                // Refresh must not silently change the target that the user sees.
                if (picked) setVersion(picked);
                void refreshVersionCatalog();
              }}>{t(!latestRelease ? 'Повторить' : 'Обновить список версий')}</button>
            </div>
          )}
          {version && !available && s.versionCatalog !== 'loading' && (
            <p role="alert">{t('Выбранная версия {v} недоступна. Выберите другую версию.', { v: version })}</p>
          )}
          <select disabled={busy || !s.versions.length} value={picked} onChange={(e) => setVersion(e.target.value)}>
            {!available && <option value={picked} disabled>{picked}</option>}
            {VERSION_GROUPS.map(([kind, label]) => {
              const list = s.versions.filter((v) => v.kind === kind);
              if (list.length === 0) return null;
              return (
                <optgroup key={kind} label={t(label)}>
                  {list.map((v) => (
                    <option key={v.id} value={v.id}>
                      {v.id}
                    </option>
                  ))}
                </optgroup>
              );
            })}
          </select>

          <div className="row g8" style={{ marginTop: 18 }}>
            <button className="btn pr" disabled={busy || !canCreate} onClick={() => void create()}>
              {busy ? t('Создаём профиль…') : t('Создать профиль')}
            </button>
            <button className="btn" disabled={busy} onClick={dismiss}>
              {t('Отмена')}
            </button>
          </div>
        </div>
      </div>
    </div>,
    document.getElementById('win') ?? document.body,
  );
}
