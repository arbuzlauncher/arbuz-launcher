// Главный экран: заставка и популярные сборки с выбором источника.
// Смена обоев живёт только в настройках — на Главной их не трогаем.
import { useMemo, useState } from 'react';
import { convertFileSrc } from '@tauri-apps/api/core';
import type { CatalogItem } from '../lib/api';
import { useCatalogQuery } from '../lib/catalog-query';
import { useT } from '../lib/i18n';
import { BUILTIN_WALLPAPERS, builtinWallpaper } from '../lib/builtin';
import { MaterialIcon } from '../lib/material-icons';
import { Icon } from '../lib/nav-icons';
import { monetLike } from '../lib/theme';
import { curInstance, useStore } from '../store';

function fmtCount(n: number): string {
  if (n >= 1_000_000) return (n / 1_000_000).toFixed(1).replace(/\.0$/, '') + 'M';
  if (n >= 1_000) return (n / 1_000).toFixed(1).replace(/\.0$/, '') + 'K';
  return String(n);
}

/** Метка на карточке сборки: загрузчик (кроме Vanilla) или первая категория. */
function badge(p: CatalogItem): string {
  const ld = p.loaders.find((l) => l.toLowerCase() !== 'vanilla');
  const raw = ld || p.categories[0] || '';
  return raw ? raw.charAt(0).toUpperCase() + raw.slice(1) : '';
}

type Source = 'modrinth' | 'curseforge';

export function Home() {
  const s = useStore();
  const t = useT();
  const inst = curInstance(s);
  const monet = monetLike(s.config.style);
  const [source, setSource] = useState<Source>('modrinth');
  const [revision, retry] = useState(0);
  const args = useMemo(() => ({
    source, kind: 'pk', query: '', loaders: [], mcVersion: null, categories: [],
    offset: 0, sort: 'downloads', instanceId: null,
  }), [source]);
  const result = useCatalogQuery(args, revision);
  const packs = result.status === 'ready' ? result.data.hits.slice(0, 8) : [];
  const goToCatalog = (item?: CatalogItem) => useStore.getState().set({
    view: 'browse', bt: 'pk', bq: '',
    src: (item?.source ?? source) === 'modrinth' ? 'Modrinth' : 'CurseForge',
    catalogTarget: item ?? null, menu: false,
  });

  const dataRoot = s.dataRoot;
  const sep = dataRoot.includes('\\') ? '\\' : '/';
  const custom = s.config.homeWallpaper;
  const customUrl = custom ? convertFileSrc(`${dataRoot}${sep}wallpapers${sep}${custom}`) : '';
  const hero =
    customUrl ||
    (inst?.wallpaper ? builtinWallpaper(inst.wallpaper) : (BUILTIN_WALLPAPERS[0]?.url ?? ''));

  return (
    <div>
      <div className="hero2">
        {hero ? <img src={hero} alt="" /> : null}
        <div className="hero-fade" />
      </div>

      <div className="home-body">
        <div className="home-head">
          <div className="home-tag">
            {monet ? (
              <MaterialIcon name="local_fire_department" size={18} />
            ) : (
              <Icon name="popular-modpacks" size={18} />
            )}
            {t('Популярные сборки').toUpperCase()}
          </div>

          <div className="src-toggle">
            <button
              type="button"
              className={'src-btn' + (source === 'modrinth' ? ' on' : '')}
              aria-pressed={source === 'modrinth'}
              onClick={() => setSource('modrinth')}
            >
              Modrinth
            </button>
            <button
              type="button"
              className={'src-btn' + (source === 'curseforge' ? ' on' : '')}
              aria-pressed={source === 'curseforge'}
              onClick={() => setSource('curseforge')}
            >
              CurseForge
            </button>
          </div>

          <button type="button" className="home-more" onClick={() => goToCatalog()}>
            {t('Открыть больше')}
          </button>
        </div>

        {result.status === 'loading' && <p className="hint" role="status">{t('Загрузка…')}</p>}
        {result.status === 'error' && (
          <div className="cat-query-state panel">
            <div role="alert">{t('Не удалось загрузить популярные сборки.')}</div>
            <button type="button" className="btn sm" onClick={() => retry((n) => n + 1)}>{t('Повторить')}</button>
          </div>
        )}
        {result.status === 'ready' && !packs.length && <p className="hint">{t('Ничего не найдено')}</p>}
        {packs.length > 0 && (
          <div className="packs-grid">
            {packs.map((p) => (
              <button
                type="button"
                className="pack-card"
                key={`${p.source}:${p.id}`}
                aria-label={p.title}
                onClick={() => goToCatalog(p)}
              >
                <span className="pack-cover">
                  {badge(p) && <span className="pack-badge">{badge(p)}</span>}
                </span>
                <span className="pack-body">
                  <span className="pack-ico">
                    {p.iconUrl ? <img src={p.iconUrl} alt="" loading="lazy" /> : p.title.charAt(0)}
                  </span>
                  <span className="pack-name">{p.title}</span>
                  <span className="pack-desc">{p.description}</span>
                  <span className="pack-meta">
                    <span>
                      <svg viewBox="0 0 24 24" aria-hidden="true">
                        <path d="M12 4v11M7 10l5 5 5-5M5 20h14" />
                      </svg>
                      {fmtCount(p.downloads)}
                    </span>
                    <span>{p.source === 'curseforge' ? 'CurseForge' : 'Modrinth'}</span>
                  </span>
                </span>
              </button>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
