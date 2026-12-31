import { useId, useRef, useState, type CSSProperties, type FormEvent } from 'react';
import { convertFileSrc } from '@tauri-apps/api/core';
import type { HomeAppearance, Instance } from '../lib/api';
import { BUILTIN_WALLPAPERS, builtinWallpaper } from '../lib/builtin';
import { HOME_COVERS, SCENES, coverArtwork, homeAccent } from '../lib/home-appearance';
import { useT } from '../lib/i18n';
import { LOADER_LABEL } from '../lib/labels';
import { SIGNATURE_THEMES, type SignatureStyle } from '../lib/theme';
import { saveHomeAppearance, useStore } from '../store';

const ACCENTS = ['#92d5bd', '#fd9587', '#cabbf0', '#f0b575', '#88bded', '#e9a1ca'];

function AppearanceEditor({ id, profile, appearance, currentAccent, currentCover, onClose }: {
  id: string;
  profile: Instance;
  appearance: HomeAppearance | undefined;
  currentAccent: string;
  currentCover: string[];
  onClose: () => void;
}) {
  const t = useT();
  const colorId = useId();
  const [cover, setCover] = useState(() => {
    const saved = appearance?.cover;
    return saved && coverArtwork(saved) ? saved : '';
  });
  const [accent, setAccent] = useState(homeAccent(appearance?.accent) ?? '');
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  async function save(e: FormEvent) {
    e.preventDefault();
    if (saving) return;
    const st = useStore.getState();
    if (!st.instances.some(p => p.id === profile.id)) return;
    setSaving(true);
    setError('');
    try {
      await saveHomeAppearance(profile.id, cover || accent ? { cover, accent } : null);
      onClose();
    } catch (e) {
      setError(String(e));
    } finally {
      setSaving(false);
    }
  }

  return (
    <form className="home-customizer" id={id} onSubmit={save} aria-label={t('Оформление профиля')}>
      <header className="home-customizer-head">
        <b>{t('Профиль: {name}', { name: profile.name })}</b>
        <span className="hint">{t('Обложка и акцент меняются только на главной.')}</span>
      </header>
      <fieldset disabled={saving}>
        <legend>{t('Обложка')}</legend>
        <div className="home-cover-grid">
          <button type="button" className="home-cover-option" aria-pressed={!cover} onClick={() => setCover('')}>
            <CoverImage key={JSON.stringify(currentCover)} candidates={currentCover} thumbnail />
            <span>{t('По умолчанию')}</span>
          </button>
          {HOME_COVERS.map(option => (
            <button type="button" className="home-cover-option" key={option.id} aria-pressed={option.id === cover} onClick={() => setCover(option.id)}>
              <img src={option.url} loading="lazy" alt="" />
              <span>{t(option.name)}</span>
            </button>
          ))}
        </div>
      </fieldset>
      <fieldset disabled={saving}>
        <legend>{t('Акцент главной')}</legend>
        <div className="home-accent-options">
          <button type="button" className="btn sm" aria-pressed={!accent} onClick={() => setAccent('')}>{t('Как в теме')}</button>
          {ACCENTS.map(color => (
            <button type="button" className="home-accent-chip" key={color} aria-label={color}
              aria-pressed={accent === color} style={{ '--swatch': color } as CSSProperties} onClick={() => setAccent(color)} />
          ))}
          <label htmlFor={colorId}>{t('Свой цвет')}</label>
          <input id={colorId} type="color" value={accent || currentAccent} onChange={(e) => setAccent(e.target.value)} />
        </div>
      </fieldset>
      {error && <div role="alert" className="home-customizer-error">{t('Не удалось сохранить оформление.')} {error}</div>}
      <footer>
        <button type="button" className="btn sm" disabled={saving} onClick={onClose}>{t('Отмена')}</button>
        <button type="submit" className="btn pr sm" disabled={saving}>{t('Сохранить')}</button>
      </footer>
    </form>
  );
}

function CoverImage({ candidates, thumbnail = false }: { candidates: string[]; thumbnail?: boolean }) {
  const [index, setIndex] = useState(0);
  const src = candidates[index];
  if (!src) return thumbnail ? <span aria-hidden="true" /> : null;
  return <img key={src} className={thumbnail ? undefined : 'home-hero-image'}
    src={src} loading={thumbnail ? 'lazy' : undefined} alt=""
    onError={() => setIndex(current => current === index ? current + 1 : current)} />;
}

export function HomeHero({ inst, appearance, style, defaultAccent }: {
  inst: Instance | null;
  appearance?: HomeAppearance;
  style?: SignatureStyle;
  defaultAccent: string;
}) {
  const dataRoot = useStore(s => s.dataRoot);
  const wallpaper = useStore(s => s.config.homeWallpaper);
  const t = useT();
  const id = useId();
  const button = useRef<HTMLButtonElement>(null);
  const [editing, setEditing] = useState(false);
  const sep = dataRoot.includes('\\') ? '\\' : '/';
  const global = dataRoot && wallpaper
    ? convertFileSrc(`${dataRoot}${sep}wallpapers${sep}${wallpaper}`) : '';
  const fallbackArtwork = style ? SCENES[style] : BUILTIN_WALLPAPERS[0]?.url ?? '';
  const inheritedArtwork = [...new Set([global, inst?.wallpaper ? builtinWallpaper(inst.wallpaper) : '', fallbackArtwork].filter(Boolean))];
  const cover = coverArtwork(appearance?.cover);
  const featured = Boolean(style || cover || homeAccent(appearance?.accent));
  const hero = [...new Set([cover, ...inheritedArtwork].filter(Boolean))];
  const close = () => {
    setEditing(false);
    button.current?.focus();
  };

  return (
    <>
      <div className={'hero2' + (featured ? ' home-hero-feature' : '')} data-home-cover={cover ? appearance?.cover : undefined}>
        <CoverImage key={JSON.stringify(hero)} candidates={hero} />
        <div className="hero-fade" />
        {featured && (
          <div className="home-hero-content">
            <div className="home-hero-kicker"><span aria-hidden="true" />{inst ? t('Текущий профиль') : 'Arbuz Launcher'}</div>
            <h1>{inst?.name || 'Minecraft'}</h1>
            {inst && (
              <div className="home-hero-meta">
                <span>Minecraft {inst.mcVersion}</span><span>{LOADER_LABEL[inst.loader]}</span>
              </div>
            )}
          </div>
        )}
        <div className="home-hero-tools">
          {style && <span className="home-hero-theme">{t(SIGNATURE_THEMES[style].name)}</span>}
          {inst && (
            <button ref={button} type="button" className="home-edit-button" aria-expanded={editing}
              aria-controls={editing ? id : undefined} onClick={() => setEditing(v => !v)}>
              <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor"
                strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                <rect x="3" y="4" width="18" height="16" rx="2" /><path d="M3 16l5-5 5 5m1-2 2.5-2.5L21 16" /><path d="M15 8.5h.02" strokeWidth="2.5" />
              </svg>
              {t('Оформление профиля')}
            </button>
          )}
        </div>
      </div>
      {editing && inst && (
        <AppearanceEditor id={id} profile={inst} appearance={appearance} currentCover={inheritedArtwork} currentAccent={defaultAccent} onClose={close} />
      )}
    </>
  );
}
