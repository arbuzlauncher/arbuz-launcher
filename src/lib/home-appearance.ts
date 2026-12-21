import type { HomeAppearance } from './api';
import { builtinWallpaper } from './builtin';
import { ink } from './color';
import { SIGNATURE_THEMES, type SignatureStyle } from './theme';
import melonIce from '../assets/theme-scenes/melon-ice.svg';
import theEnd from '../assets/theme-scenes/the-end.svg';
import campfire from '../assets/theme-scenes/campfire.svg';

export const SCENES: Record<SignatureStyle, string> = {
  'melon-ice': melonIce,
  'the-end': theEnd,
  campfire,
};

const scenes = Object.keys(SCENES) as SignatureStyle[];
export const HOME_COVERS = [
  ...scenes.map(id => ({ id, name: SIGNATURE_THEMES[id].name, url: SCENES[id] })),
  ...[
    { id: 'wallpaper_minecraft_caves_cliffs(part2)_1920x1080', name: 'Пещеры и скалы', token: 'caves' },
    { id: 'wallpaper_minecraft_buzzybees_1920x1080', name: 'Пчелиные поля', token: 'bees' },
    { id: 'wallpaper_minecraft_nether_update_1920x1080', name: 'Нижний мир', token: 'nether' },
    { id: 'wallpaper_minecraft_trickytrials_1920x1080', name: 'Испытания', token: 'trials' },
  ].map(c => ({ id: c.token, name: c.name, url: builtinWallpaper(c.id) })).filter(c => c.url),
];

export const coverArtwork = (id?: string) => HOME_COVERS.find(c => c.id === id)?.url ?? '';
export const homeAccent = (color?: string) => /^#[0-9a-f]{6}$/i.test(color ?? '') ? color : undefined;
export const profileAppearance = (profiles: Record<string, HomeAppearance> | undefined, id?: string): HomeAppearance | undefined =>
  id && profiles && Object.prototype.hasOwnProperty.call(profiles, id) ? profiles[id] : undefined;

export const playAccent = (color?: string) => color ? ({
  '--home-action': color,
  '--home-on-action': ink(color),
}) : undefined;
