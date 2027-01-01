import { useShallow } from 'zustand/react/shallow';
import { useEffect, useState, type CSSProperties } from 'react';
import { convertFileSrc } from '@tauri-apps/api/core';
import { open, save } from '@tauri-apps/plugin-dialog';
import { api, type Config } from '../lib/api';
import { onProgress } from '../lib/events';
import { refreshLauncherUpdate } from '../lib/launcherUpdates';
import { LANG_EN, LANGS, normLang, useT } from '../lib/i18n';
import { isSignatureStyle } from '../lib/theme';
import { useInstalledJava, flushConfig, importGlobalSettings, refreshInstalledJava, setConfigLive, useStore } from '../store';
import { AiSettings } from './AiSettings';
import { AnimSettings } from './AnimSettings';
import { ColorPicker, PRESET_COLORS } from './ColorPicker';
import { Toggle } from './Controls';
import { PluginsPanel } from './PluginsPanel';
import { ThemeEnginePanel } from './ThemeEnginePanel';
import { ThemePicker } from './ThemePicker';

type ToggleKey = 'closeOnLaunch' | 'showConsole' | 'hideEmpty' | 'checkLauncherUpdates' | 'closeToTray' | 'showPlaytimeStats';

const TOGGLES: [ToggleKey, string][] = [
  ['closeOnLaunch', 'Скрывать лаунчер при запуске игры'],
  ['showConsole', 'Показывать консоль игры'],
  ['hideEmpty', 'Скрывать пустые профили'],
  ['showPlaytimeStats', 'Показывать статистику времени игры'],
  ['checkLauncherUpdates', 'Проверять обновления лаунчера'],
  ['closeToTray', 'Прятать в трей при закрытии'],
];

export function AppSettings() {
  const s = useStore(useShallow(s => ({
    config: s.config,
    configFileBusy: s.configFileBusy,
    configSaveError: s.configSaveError,
    dataRoot: s.dataRoot,
    javaListError: s.javaListError,
    javaListStatus: s.javaListStatus,
    javas: s.javas,
    setConfig: s.setConfig,
    toastMsg: s.toastMsg,
  })));
  const t = useT();
  const c = s.config;
  useInstalledJava();
  const [apiKey, setApiKey] = useState(c.curseforgeApiKey);
  const [proxyPass, setProxyPass] = useState(c.proxyPass);
  const set = (patch: Partial<Config>) => s.setConfig({ ...c, ...patch });
  // Акцент меняется перетаскиванием: пишем на диск с задержкой, а не на каждый пиксель.
  const setAccent = (accent: string) => setConfigLive({ ...useStore.getState().config, accent });
  const [javaBusy, setJavaBusy] = useState<number | null>(null);
  const [javaPct, setJavaPct] = useState(0);

  // Прогресс скачивания JRE приходит событием с id "java".
  useEffect(() => {
    let un: (() => void) | null = null;
    let dead = false;
    void onProgress((p) => {
      if (!dead && p.id === 'java') setJavaPct(p.pct);
    }).then((f) => {
      if (dead) f();
      else un = f;
    });
    return () => {
      dead = true;
      un?.();
    };
  }, []);

  const installJava = async (major: number) => {
    setJavaBusy(major);
    setJavaPct(0);
    try {
      await api.installJava(major);
      useStore.getState().toastMsg(t('Java {v} установлена', { v: major }));
      await refreshInstalledJava().catch(() => { /* The list shows the read error. */ });
    } catch (e) {
      useStore.getState().toastMsg(String(e));
    } finally {
      setJavaBusy(null);
    }
  };

  const findJavas = async () => {
    try {
      const list = await refreshInstalledJava();
      if (list !== null) useStore.getState().toastMsg(
        list.length ? t('Найдено установок Java: {n}', { n: list.length }) : t('Java не найдена'),
      );
    } catch (e) {
      useStore.getState().toastMsg(String(e));
    }
  };

  /** Сохраняет настройки (тема, язык, Java, изоляция…) в JSON-файл. */
  const exportSettings = async () => {
    const st = useStore.getState();
    if (st.configFileBusy) return;
    st.set({ configFileBusy: 'export' });
    try {
      const dest = await save({
        defaultPath: 'arbuz-launcher-settings.json',
        filters: [{ name: 'JSON', extensions: ['json'] }],
      });
      if (!dest) return;
      await flushConfig();
      await api.exportSettings(dest);
      useStore.getState().toastMsg(t('Настройки сохранены в файл'));
    } catch (e) {
      useStore.getState().toastMsg(String(e));
    } finally { st.set({ configFileBusy: null }); }
  };

  /** Читает JSON-файл настроек и сразу применяет его. */
  const importSettings = async () => {
    const st = useStore.getState();
    if (st.configFileBusy) return;
    st.set({ configFileBusy: 'import' });
    try {
      const p = await open({
        multiple: false,
        directory: false,
        filters: [{ name: 'JSON', extensions: ['json'] }],
      });
      if (typeof p !== 'string') return;
      await importGlobalSettings(p);
      useStore.getState().toastMsg(t('Настройки импортированы'));
    } catch (e) {
      useStore.getState().toastMsg(String(e));
    } finally { st.set({ configFileBusy: null }); }
  };

  const pickHomeWallpaper = async () => {
    try {
      const p = await open({
        multiple: false,
        directory: false,
        filters: [{ name: 'Wallpaper', extensions: ['png', 'jpg', 'jpeg', 'webp'] }],
      });
      if (typeof p !== 'string') return;
      const name = await api.setHomeWallpaper(p);
      const st = useStore.getState();
      st.setConfig({ ...st.config, homeWallpaper: name });
    } catch (e) {
      useStore.getState().toastMsg(String(e));
    }
  };

  const clearHomeWallpaper = async () => {
    try {
      await api.clearHomeWallpaper();
      const st = useStore.getState();
      st.setConfig({ ...st.config, homeWallpaper: null });
    } catch (e) {
      useStore.getState().toastMsg(String(e));
    }
  };

  const root = s.dataRoot;
  const sep = root.includes('\\') ? '\\' : '/';
  const homeWp = c.homeWallpaper ? convertFileSrc(`${root}${sep}wallpapers${sep}${c.homeWallpaper}`) : '';

  const openData = async () => {
    try {
      await api.openDataFolder();
    } catch (e) {
      useStore.getState().toastMsg(String(e));
    }
  };

  const checkUpd = async () => {
    try {
      if (await refreshLauncherUpdate('manual') === 'current') s.toastMsg(t('У вас последняя версия лаунчера.'));
    } catch (e) {
      s.toastMsg(String(e));
    }
  };

  return (
    <>
      <div className="hd">
        <div className="lb">{t('Настройки')}</div>
        {s.configSaveError && (
          <div className="panel" role="alert" style={{ maxWidth: 660, padding: 12, margin: '12px 0' }}>
            <div>{s.configSaveError}</div>
            <button type="button" className="btn sm" onClick={() => void flushConfig().catch((e) => s.toastMsg(String(e)))}>
              {t('Попробовать снова')}
            </button>
          </div>
        )}
        <div className="ttl">{t('Внешний вид и поведение')}</div>
        <div className="tabs" />
      </div>
      <div className="pg">
        <div className="app-settings-columns">
          <div>
            <ThemePicker />

            <h2>{t('Акцентный цвет')}</h2>
            {isSignatureStyle(c.style) ? (
              <div className="panel appearance-help">
                {t('У этой темы своя палитра. Акцент отдельного профиля можно изменить на главной.')}
              </div>
            ) : <div className="panel" style={{ padding: 20 }}>
              <div className="accent-row">
                <ColorPicker value={c.accent} onChange={setAccent} title={t('Акцентный цвет')} size={46} />
                <div className="accent-meta">
                  <b>{c.accent.toUpperCase()}</b>
                  <span className="hint">{t('Нажмите, чтобы выбрать цвет')}</span>
                </div>
                <span style={{ flex: 1 }} />
                <button className="btn sm" onClick={() => setAccent('#5fb339')}>
                  {t('Сбросить')}
                </button>
              </div>
              <div className="accent-presets">
                {PRESET_COLORS.map((col) => (
                  <button
                    key={col}
                    type="button"
                    className={'cp-swatch' + (c.accent.toLowerCase() === col ? ' on' : '')}
                    style={{ background: col }}
                    title={col}
                    onClick={() => setAccent(col)}
                  />
                ))}
              </div>
              <div className="hint" style={{ margin: '10px 0 16px' }}>
                {c.style === 'monet'
                  ? t('Из выбранного цвета строится вся палитра Monet: фоны, карточки, кнопки и заставки.')
                  : c.style === 'catppuccin'
                    ? t('Catppuccin использует официальную палитру Mocha или Latte — выбранный цвет на неё не влияет.')
                    : c.style === 'dracula'
                      ? t('Dracula использует официальную палитру Dracula (тёмная) и Alucard (светлая) — выбранный цвет на неё не влияет.')
                      : c.style === 'amoled'
                        ? t('AMOLED: чистый чёрный фон. Цвет применяется к кнопке «Играть», выбранным пунктам и переключателям.')
                        : t('Цвет применяется к кнопке «Играть», выбранным пунктам и переключателям.')}
              </div>
              <div className="row g8">
                <button className="btn pr">{t('Кнопка')}</button>
                <button className="btn">{t('Вторичная')}</button>
                <div className="tg on" />
                <div className="ck on" style={{ width: 'auto' }}>
                  <i />
                </div>
              </div>
            </div>}

            <h2>{t('Обои главной')}</h2>
            <div className="panel" style={{ padding: 16 }}>
              <div className="wp-row">
                <div className="wp-thumb">
                  {homeWp ? <img src={homeWp} alt="" /> : <span className="hint">{t('По умолчанию')}</span>}
                </div>
                <div className="wp-actions">
                  <button className="btn sm" onClick={() => void pickHomeWallpaper()}>
                    {t('Выбрать обои')}
                  </button>
                  {c.homeWallpaper && (
                    <button className="btn sm" onClick={() => void clearHomeWallpaper()}>
                      {t('Сбросить')}
                    </button>
                  )}
                </div>
              </div>
              <div className="hint" style={{ marginTop: 10 }}>
                {t('PNG, JPG или WEBP. Обои показываются на главной.')}
              </div>
            </div>

            <h2>{t('Java по умолчанию')}</h2>
            <div className="panel">
              <button className="btn sm" type="button" aria-pressed={!c.defaultJavaPath}
                onClick={() => set({defaultJavaPath: null})}>{t('Автоматически')}</button>
              {s.javas.map((j, n) => (
                <div
                  className="lr"
                  key={j.path}
                  style={{ cursor: 'pointer', alignItems: 'center', '--i': n } as CSSProperties}
                  role="radio" aria-checked={c.defaultJavaPath === j.path} tabIndex={0}
                  onKeyDown={(e) => {
                    if (e.key === ' ' || e.key === 'Enter') { e.preventDefault(); set({ defaultJava: j.major, defaultJavaPath: j.path }); }
                  }}
                  onClick={() => set({ defaultJava: j.major, defaultJavaPath: j.path })}
                >
                  <div className={'ck' + (c.defaultJavaPath === j.path ? ' on' : '')} style={{ padding: 0 }}>
                    <i style={{ borderRadius: '50%' }} />
                  </div>
                  <div className="d">
                    <b style={{ fontWeight: 500 }}>Java {j.major}</b> <span className="hint">{j.version}</span>
                    <div className="hint">{j.path}</div>
                  </div>
                </div>
              ))}
              {(s.javaListStatus === 'idle' || s.javaListStatus === 'loading') && <p className="hint" role="status">{t('Ищу Java…')}</p>}
              {s.javaListStatus === 'error' && <p className="hint" role="alert">
                {t('Не удалось прочитать список Java.')} {s.javaListError}
              </p>}
              {s.javaListStatus === 'ready' && s.javas.length === 0 && (
                <div className="hint" style={{ padding: 16 }}>
                  {t('Java не найдена. Нажмите «Найти автоматически».')}
                </div>
              )}
            </div>
            <div style={{ marginTop: 10 }}>
              <button className="btn sm" disabled={javaBusy !== null} onClick={() => void findJavas()}>
                {t('Найти автоматически')}
              </button>
            </div>

            <div className="hint" style={{ marginTop: 18 }}>{t('Скачать Java')}</div>
            <div className="row g8" style={{ marginTop: 6, flexWrap: 'wrap' }}>
              {[8, 17, 21, 25].map((m) => (
                <button
                  key={m}
                  className="btn sm"
                  disabled={javaBusy !== null}
                  onClick={() => void installJava(m)}
                >
                  {javaBusy === m
                    ? `${t('Установка Java {v}…', { v: m })} ${Math.round(javaPct)}%`
                    : `Java ${m}`}
                </button>
              ))}
            </div>
            <div className="hint" style={{ marginTop: 6 }}>
              {t('Скачивается JRE Adoptium и распаковывается в папку данных')}
            </div>
          </div>

          <div>
            <h2>{t('Язык')}</h2>
            <label className="l" style={{ marginTop: 0 }}>
              {t('Язык интерфейса')}
            </label>
            <select value={normLang(c.lang)} onChange={(e) => set({ lang: e.target.value })}>
              {LANGS.map((l) => (
                <option key={l.id} value={l.id}>
                  {LANG_EN[l.id] && LANG_EN[l.id] !== l.name
                    ? `${l.name} — ${LANG_EN[l.id]}`
                    : l.name}
                </option>
              ))}
            </select>

            <h2>{t('Лаунчер')}</h2>
            <div className="panel" style={{ padding: '6px 18px' }}>
              {TOGGLES.map(([key, label]) => (
                <div className="sw" key={key}>
                  <span>{t(label)}</span>
                  <Toggle label={t(label)} on={c[key]} onClick={() => set({ [key]: !c[key] } as Partial<Config>)} />
                </div>
              ))}
            </div>
            <div className="row g8" style={{ marginTop: 10 }}>
              <button className="btn sm" onClick={() => void checkUpd()}>
                {t('Проверить обновления лаунчера')}
              </button>
            </div>
            {c.closeToTray && (
              <div className="hint" style={{ marginTop: 8 }}>
                {t('Закрытие окна не выключает лаунчер: он остаётся в трее. Выход — через меню иконки в трее.')}
              </div>
            )}
            <label className="l" style={{ marginTop: 18 }}>
              {t('API-ключ CurseForge')}
            </label>
            <input
              type="text"
              value={apiKey}
              placeholder={t('необязательно')}
              onChange={(e) => setApiKey(e.target.value)}
              onBlur={() => set({ curseforgeApiKey: apiKey })}
            />
            <div className="hint" style={{ marginTop: 6 }}>
              {t('Без ключа каталог CurseForge работает через публичный прокси')}
            </div>
            <label className="l" style={{ marginTop: 18 }}>
              {t('Папка данных')}
            </label>
            <div className="row g8">
              <div style={{ flex: 1 }}>
                <input type="text" value={s.dataRoot} readOnly />
              </div>
              <button className="btn sm" onClick={() => void openData()}>
                {t('Открыть')}
              </button>
            </div>
          </div>
        </div>

        <h2 style={{ marginTop: 28 }}>{t('Экспериментальные')}</h2>
        <div className="panel" style={{ padding: '6px 18px', maxWidth: 660 }}>
          <div className="sw">
            <span>{t('Дополнительные темы')}</span>
            <Toggle label={t('Дополнительные темы')} on={c.experimentalThemes} onClick={() => set({ experimentalThemes: !c.experimentalThemes })} />
          </div>
          <ThemeEnginePanel />
          <PluginsPanel />
          <div className="sw" style={{ marginTop: 14 }}>
            <span>{t('Защита Fractureiser')}</span>
            <Toggle label={t('Защита Fractureiser')} on={c.fractureiserGuard} onClick={() => set({ fractureiserGuard: !c.fractureiserGuard })} />
          </div>
          <div className="hint" style={{ paddingBottom: 12 }}>
            {t('Проверяет моды при каждом запуске лаунчера, после скачивания и перед стартом игры. Заражённые файлы отправляются в карантин профиля.')}
          </div>
          <div className="sw">
            <span>{t('Включить анимации')}</span>
            <Toggle label={t('Включить анимации')} on={c.anim.enabled} onClick={() => set({ anim: { ...c.anim, enabled: !c.anim.enabled } })} />
          </div>
          {(c.lang === 'ru' || c.lang === 'en') && (
            <>
              <div className="sw">
                <span>{t('Ускоритель лаунчера')}</span>
                <Toggle label={t('Ускоритель лаунчера')} on={c.launcherAccel} onClick={() => set({ launcherAccel: !c.launcherAccel })} />
              </div>
              <div className="hint" style={{ paddingBottom: 12 }}>
                {t('Если сборки медленно скачиваются, включите эту функцию.')}
              </div>
            </>
          )}
          <div className="sw">
            <span>{t('Использовать прокси')}</span>
            <Toggle label={t('Использовать прокси')} on={c.proxyEnabled} onClick={() => set({ proxyEnabled: !c.proxyEnabled })} />
          </div>
          {c.proxyEnabled && (
            <>
              <div className="sw">
                <span>{t('Тип прокси')}</span>
                <select
                  style={{ width: 220 }}
                  value={c.proxyKind}
                  onChange={(e) => set({ proxyKind: e.target.value })}
                >
                  <option value="http">{t('HTTP')}</option>
                  <option value="socks5">{t('SOCKS5')}</option>
                  <option value="socks5h">{t('SOCKS5h')}</option>
                </select>
              </div>
              <div className="sw">
                <span>{t('Адрес прокси')}</span>
                <input
                  type="text"
                  style={{ width: 220 }}
                  placeholder="127.0.0.1"
                  value={c.proxyHost}
                  onChange={(e) => setConfigLive({ ...c, proxyHost: e.target.value })}
                />
              </div>
              <div className="sw">
                <span>{t('Порт')}</span>
                <input
                  type="number"
                  min={1}
                  max={65535}
                  style={{ width: 220 }}
                  value={c.proxyPort}
                  onChange={(e) => {
                    const n = parseInt(e.target.value, 10);
                    if (!Number.isFinite(n)) return;
                    setConfigLive({ ...c, proxyPort: Math.min(65535, Math.max(1, n)) });
                  }}
                />
              </div>
              <div className="sw">
                <span>{t('Логин')}</span>
                <input
                  type="text"
                  style={{ width: 220 }}
                  value={c.proxyUser}
                  onChange={(e) => setConfigLive({ ...c, proxyUser: e.target.value })}
                />
              </div>
              <div className="sw">
                <span>{t('Пароль')}</span>
                <input
                  type="password"
                  style={{ width: 220 }}
                  value={proxyPass}
                  onChange={(e) => setProxyPass(e.target.value)}
                  onBlur={() => set({ proxyPass })}
                />
              </div>
            </>
          )}
          <div className="hint" style={{ padding: '4px 0 12px' }}>
            {c.proxyEnabled && !c.proxyHost.trim()
              ? t('Укажите хост и порт прокси.')
              : c.proxyEnabled
                ? t('Все HTTP(S)-запросы лаунчера идут через прокси. Если прокси включён, ускоритель не используется.')
                : t('HTTP, SOCKS5 или SOCKS5 с удалённым DNS. Локальные адреса идут напрямую.')}
          </div>
          <AiSettings />
          <div className="sw">
            <span>{t('Включить изоляцию')}</span>
            <Toggle label={t('Включить изоляцию')} on={c.modIsolationEnabled} onClick={() => set({ modIsolationEnabled: !c.modIsolationEnabled })} />
          </div>
          <div className="hint" style={{ paddingBottom: 12 }}>
            {t('Игра запускается в песочнице: мод не может писать за пределами папки профиля. На стандартном и жёстком уровнях он ещё и не может запускать другие программы.')}
          </div>
          <div className="sw" style={{ opacity: c.modIsolationEnabled ? 1 : 0.45 }}>
            <span>{t('Запретить буфер обмена')}</span>
            <Toggle
              label={t('Запретить буфер обмена')}
              disabled={!c.modIsolationEnabled}
              on={c.modIsolationClipboard}
              onClick={() => {
                if (c.modIsolationEnabled) set({ modIsolationClipboard: !c.modIsolationClipboard });
              }}
            />
          </div>
          <div className="hint" style={{ paddingBottom: 12 }}>
            {t('Игра не сможет читать и писать буфер обмена. Может сломать копирование в чате, но не саму игру.')}
          </div>
          <div className="seg" style={{ marginBottom: 12, opacity: c.modIsolationEnabled ? 1 : 0.45 }}>
            {(['min', 'std', 'strict'] as const).map((lv) => (
              <button
                key={lv}
                type="button"
                disabled={!c.modIsolationEnabled}
                className={c.modIsolationLevel === lv ? 'on' : ''}
                onClick={() => set({ modIsolationLevel: lv })}
              >
                {t(lv === 'min' ? 'Минимальная' : lv === 'std' ? 'Стандартная' : 'Жёсткая')}
              </button>
            ))}
          </div>
          <div className="hint" style={{ paddingBottom: 4 }}>
            {t('Минимальная: игра в песочнице — не может писать за пределами папки профиля. Стандартная: ещё и не может запускать другие программы.')}
          </div>
          <div className="hint" style={{ paddingBottom: 12 }}>
            {t('Жёсткая: то же плюс отдельные HOME/APPDATA/TEMP внутри профиля.')}
          </div>
          <div className="sw">
            <span>{t('Сканер модов')}</span>
            <Toggle label={t('Сканер модов')} on={c.scannerEnabled} onClick={() => set({ scannerEnabled: !c.scannerEnabled })} />
          </div>
          <div className="hint" style={{ paddingBottom: 4 }}>
            {t('Перед запуском моды проверяются на подозрительные признаки: отправка данных на сторонние серверы, запуск процессов, обфускация и другое. Отчёт — во вкладке «Безопасность» профиля.')}
          </div>
          <div className="seg" style={{ margin: '8px 0 12px', opacity: c.scannerEnabled ? 1 : 0.45 }}>
            {(['normal', 'strict', 'paranoid'] as const).map((m) => (
              <button
                key={m}
                type="button"
                disabled={!c.scannerEnabled}
                className={c.scannerMode === m ? 'on' : ''}
                onClick={() => set({ scannerMode: m })}
              >
                {t(m === 'normal' ? 'Обычный' : m === 'strict' ? 'Усиленный' : 'Параноидальный')}
              </button>
            ))}
          </div>
          <div className="hint" style={{ paddingBottom: 4 }}>
            {t('Обычный: блокировка только при опасных признаках, подозрительные — на ваше усмотрение. Хеш мода с Modrinth заметно снижает оценку.')}
          </div>
          <div className="hint" style={{ paddingBottom: 4 }}>
            {t('Усиленный: ниже порог блокировки подтверждённых сочетаний признаков; обычные нативные библиотеки и обфускация сами по себе не блокируются.')}
          </div>
          <div className="hint" style={{ paddingBottom: 12 }}>
            {t('Параноидальный: проверяет происхождение и значимые признаки. В карантин автоматически попадают только известные вредоносные файлы.')}
          </div>
          <div className="sw">
            <span>{t('ИИ-заметки сканера')}</span>
            <Toggle label={t('ИИ-заметки сканера')} on={c.aiScanner} onClick={() => set({ aiScanner: !c.aiScanner })} />
          </div>
          <div className="hint" style={{ paddingBottom: 12 }}>
            {t('Внимание: для подозрительных модов найденные фрагменты кода (строки, имена классов) отправляются на сторонний ИИ-сервис, чтобы получить пояснение. Заметка не влияет на оценку сканера.')}
          </div>
        </div>
        <div className="hint" style={{ marginTop: 6 }}>
          {t('По умолчанию доступна только плоская тема.')}
        </div>

        {c.anim.enabled && (
          <>
            <h2 style={{ marginTop: 24 }}>{t('Анимации')}</h2>
            <AnimSettings />
          </>
        )}

        <h2 style={{ marginTop: 24 }}>{t('Настройки лаунчера')}</h2>
        <div className="panel" style={{ padding: 14 }}>
          <div className="hint" style={{ marginBottom: 10 }}>
            {t('Экспорт и импорт настроек: тема, язык, Java, изоляция и прочее. Аккаунты и профили не затрагиваются.')}
          </div>
          <div className="row g8" style={{ flexWrap: 'wrap' }}>
            <button className="btn sm" disabled={!!s.configFileBusy} aria-busy={s.configFileBusy === 'export'} onClick={() => void exportSettings()}>
              {t('Экспортировать настройки')}
            </button>
            <button className="btn sm" disabled={!!s.configFileBusy} aria-busy={s.configFileBusy === 'import'} onClick={() => void importSettings()}>
              {t('Импортировать настройки')}
            </button>
          </div>
        </div>
      </div>
    </>
  );
}
