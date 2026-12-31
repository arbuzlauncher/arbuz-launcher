// Страница установки: только настройки (без отдельной вкладки «Играть»).
import { useLayoutEffect } from 'react';
import { useT } from '../lib/i18n';
import { LOADER_LABEL } from '../lib/labels';
import { curInstance, loadProfileContent, loadProfileWorlds, useStore } from '../store';
import { InstanceSettings } from './InstanceSettings';

export function ProfileView() {
  const t = useT();
  const inst = useStore(curInstance);
  const instId = inst?.id ?? null;

  const live = useStore(s => !!(instId && s.live[instId]));
  const needsContent = useStore(s => s.sec === 'c');
  const needsWorlds = useStore(s => s.sec === 'm' || s.sec === 'bm');
  useLayoutEffect(() => {
    if (instId && needsContent) void loadProfileContent(instId);
  }, [instId, inst?.gameDir, needsContent, live]);
  useLayoutEffect(() => {
    if (instId && needsWorlds) void loadProfileWorlds(instId);
  }, [instId, inst?.gameDir, needsWorlds, live]);

  if (!inst) return null;

  return (
    <div className="screen">
      <div className="screen-head">
        <div>
          <div className="screen-title">{inst.name}</div>
          <div className="screen-sub">
            {LOADER_LABEL[inst.loader]} {inst.mcVersion}
          </div>
        </div>
        <button className="btn" onClick={() => useStore.getState().set({ view: 'installs' })}>
          {t('Назад')}
        </button>
      </div>
      <InstanceSettings inst={inst} />
    </div>
  );
}
