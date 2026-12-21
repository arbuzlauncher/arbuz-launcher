import { useEffect, useState } from 'react';
import { create } from 'zustand';
import { api, type LanShare as Share, type P2pShare, type Room } from '../lib/api';
import { useT } from '../lib/i18n';
import { MaterialIcon } from '../lib/material-icons';
import { Icon } from '../lib/nav-icons';
import { monetLike } from '../lib/theme';
import { effectiveStyle, useStore } from '../store';
import { curAccount } from '../store';

type Channel = 'room' | 'router';
type Operation = { busy: boolean; revision: number };

// Game tab and Co-op can mount different cards against the same native
// channels. A pending action survives profile/route changes.
const useChannelOperations = create<Record<Channel, Operation>>()(() => ({
  room: { busy: false, revision: 0 },
  router: { busy: false, revision: 0 },
}));
function setChannelBusy(channel: Channel, busy: boolean) {
  useChannelOperations.setState(state => ({
    [channel]: { busy, revision: state[channel].revision + 1 },
  }));
}
function currentRead(channel: Channel, revision: number) {
  const operation = useChannelOperations.getState()[channel];
  return !operation.busy && operation.revision === revision;
}

type ReadStatus = 'loading' | 'confirmed' | 'unknown';
type ChannelState = {
  share: Share | null;
  shareStatus: ReadStatus;
  p2p: P2pShare | null;
  roomStatus: ReadStatus;
  room: Room | null;
  errors: Record<Channel, string | null>;
};
const useChannelState = create<ChannelState>()(() => ({
  share: null, shareStatus: 'loading', p2p: null, roomStatus: 'loading', room: null,
  errors: { room: null, router: null },
}));
const confirmShare = (share: Share | null) => useChannelState.setState({ share, shareStatus: 'confirmed' });
const setRoom = (room: Room | null) => useChannelState.setState({ room });
const setError = (channel: Channel, error: string | null) =>
  useChannelState.setState(state => ({ errors: { ...state.errors, [channel]: error } }));
const setP2p = (next: P2pShare | null) => useChannelState.setState(previous => ({
  p2p: next, roomStatus: 'confirmed',
  ...(previous.p2p?.code !== next?.code || previous.p2p?.hosting !== next?.hosting ? { room: null } : {}),
}));

/** Игра по сети: P2P по коду (проброс порта не нужен) либо доступ через
 *  роутер по UPnP, если у него есть внешний IP. */
export function LanShare({
  id,
  live,
  always,
}: {
  id: string;
  live: boolean;
  always?: boolean;
}) {
  const t = useT();
  const monet = monetLike(useStore(effectiveStyle));
  const share = useChannelState(s => s.share);
  const p2p = useChannelState(s => s.p2p);
  const [code, setCode] = useState('');
  const [join, setJoin] = useState(false);
  const roomOperation = useChannelOperations(s => s.room);
  const routerOperation = useChannelOperations(s => s.router);
  const busy = roomOperation.busy || routerOperation.busy;
  const shareStatus = useChannelState(s => s.shareStatus);
  const [shareRefresh, retryShare] = useState(0);
  const [roomRefresh, retryRoom] = useState(0);
  const roomStatus = useChannelState(s => s.roomStatus);
  const errors = useChannelState(s => s.errors);
  const [note, setNote] = useState<string | null>(null);
  /** Кто в комнате и кто владелец (одинаково у всех, кроме `me`). */
  const room = useChannelState(s => s.room);
  const hostProfile = useStore(s => s.instances.find(i => i.id === p2p?.profileId));
  const shareProfile = useStore(s => s.instances.find(i => i.id === share?.profileId));
  const selectHost = () => {
    if (hostProfile) useStore.getState().set({ sel: hostProfile.id });
  };

  /** Как зовут игрока: имя аккаунта (или пусто — тогда «Вы»). */
  const myName = () => curAccount(useStore.getState())?.name ?? '';

  useEffect(() => {
    if (routerOperation.busy) return;
    let alive = true;
    let timer: number | undefined;
    const rev = routerOperation.revision;
    const refresh = async () => {
      try {
        const value = await api.netActive();
        if (alive && currentRead('router', rev)) {
          confirmShare(value);
        }
      } catch {
        if (alive && currentRead('router', rev)) {
          // A failed read is not confirmation that the router closed the port.
          useChannelState.setState({ shareStatus: 'unknown' });
        }
      } finally {
        if (alive) timer = window.setTimeout(() => void refresh(), 3000);
      }
    };
    void refresh();
    return () => { alive = false; window.clearTimeout(timer); };
  }, [routerOperation, shareRefresh]);

  // A read from before or during a shared transition must not replace a
  // newly acknowledged room, even when the card was unmounted in between.
  useEffect(() => {
    if (roomOperation.busy) return;
    let alive = true;
    let timer: number | undefined;
    const rev = roomOperation.revision;
    const isCurrent = () => alive && currentRead('room', rev);
    const load = async () => {
      try {
        const next = await api.p2pActive();
        if (!isCurrent()) return;
        setP2p(next);
        if (!next) {
          setRoom(null);
          return;
        }
        try {
          const players = await api.p2pRoomState();
          if (isCurrent()) setRoom(players);
        } catch {
          // Unavailable participants don't make an acknowledged room vacant.
        }
      } catch {
        if (isCurrent()) useChannelState.setState({ roomStatus: 'unknown' });
      } finally {
        if (alive) timer = window.setTimeout(() => void load(), 2000);
      }
    };
    void load();
    return () => { alive = false; window.clearTimeout(timer); };
  }, [roomOperation, roomRefresh]);

  const changeChannel = async (channel: Channel, change: () => Promise<void>) => {
    const current = useChannelOperations.getState();
    if (current.room.busy || current.router.busy) return;
    setChannelBusy(channel, true);
    setError(channel, null);
    setNote(null);
    try {
      await change();
    } catch (e) {
      setError(channel, String(e));
    } finally {
      setChannelBusy(channel, false);
    }
  };
  const changeRoom = (change: () => Promise<void>) => changeChannel('room', change);

  // Одноразовые сообщения комнаты: «исключили», «связь потерялась».
  // Слушаем всегда: после исключения комнаты уже нет, а сказать надо.
  useEffect(() => {
    let alive = true;
    const check = () => {
      void api
        .p2pNotice()
        .then((n) => {
          if (!n || !alive) return;
          const text =
            n === 'Вас исключили из комнаты'
              ? t('Вас исключили из комнаты')
              : n === 'Связь с комнатой потерялась'
                ? t('Связь с комнатой потерялась')
                : n;
          setNote(text);
          useStore.getState().toastMsg(text);
        })
        .catch(() => {});
    };
    check();
    const timer = window.setInterval(check, 3000);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  }, [t]);

  const addr = share ? (share.host ? `${share.host}:${share.port}` : share.local) : '';

  const copy = (text: string, msg: string) => {
    void navigator.clipboard
      .writeText(text)
      .then(() => useStore.getState().toastMsg(msg))
      .catch(() => setNote(t('Скопируйте вручную.')));
  };

  // Комнату можно создать заранее: порт лаунчер найдёт сам, когда мир откроют.
  const host = () => changeRoom(async () => {
    const current = useChannelState.getState();
    if (current.roomStatus !== 'confirmed' || current.p2p) return;
    if (!id) { setNote(t('Сначала выберите профиль игры.')); return; }
    setP2p(await api.p2pRoom(id, myName()));
    setRoom(null);
  });

  const connect = () => changeRoom(async () => {
    const current = useChannelState.getState();
    if (current.roomStatus !== 'confirmed' || current.p2p) return;
    setP2p(await api.p2pJoin(code.trim(), myName()));
    setRoom(null);
    setJoin(false);
  });

  const drop = () => changeRoom(async () => {
    await api.p2pStop();
    setP2p(null);
    setRoom(null);
  });

  /** Выгнать игрока: хозяин делает это сам, владелец-гость — просит хозяина. */
  const kick = (slot: number) => changeRoom(async () => {
    await api.p2pKick(slot);
  });

  /** Передать права владельца другому игроку. */
  const makeAdmin = (slot: number) => changeRoom(async () => {
    await api.p2pAdmin(slot);
    setRoom(await api.p2pRoomState());
  });

  /** Новый код: старый перестаёт пускать, подключённые остаются. */
  const regen = () => changeRoom(async () => {
    setP2p(await api.p2pNewCode());
    useStore.getState().toastMsg(t('Код обновлён'));
  });

  const open = () => changeChannel('router', async () => {
    if (!id || share || shareStatus !== 'confirmed') return;
    const port = await api.lanPort(id);
    if (!port) {
      setNote(t('Сначала откройте мир для сети: в игре Esc → «Открыть для сети…».'));
      return;
    }
    const value = await api.netShare(id, port);
    confirmShare(value);
  });

  const close = () => changeChannel('router', async () => {
    if (!share) return;
    await api.netUnshare(share.profileId);
    confirmShare(null);
  });

  if (!always && !live && !share && !p2p) return null;

  return (
    <div className="panel lan-card">
      <div className="row g8" style={{ justifyContent: 'space-between' }}>
        <div>
          <b style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
            {monet ? <MaterialIcon name="person_add" size={18} /> : <Icon name="coop" size={16} />}
            {t('Играть с друзьями')}
          </b>
          <div className="hint">
            {t('Другу не нужен белый IP и настройка роутера — просто передайте ему код.')}
          </div>
        </div>
        {p2p && (
          <button className="btn sm" disabled={busy} onClick={() => void drop()}>
            {t('Остановить канал')}
          </button>
        )}
      </div>

      {roomStatus === 'loading' && !roomOperation.busy &&
        <p className="hint" role="status">{t('Проверяю состояние комнаты…')}</p>}
      {roomStatus === 'unknown' && <div className="row g8" style={{ marginTop: 8 }}>
        <span className="hint" role="status">{t('Не удалось проверить состояние комнаты.')}</span>
        <button className="btn sm" disabled={busy} onClick={() => retryRoom(n => n + 1)}>{t('Повторить')}</button>
      </div>}

      {p2p ? (
        <div style={{ marginTop: 10 }}>
          <div className="hint" style={{ marginBottom: 6 }}>
            {p2p.hosting ? t('Код комнаты') : t('Адрес для Minecraft')}
          </div>
          <div className="row g8" style={{ flexWrap: 'wrap' }}>
            {p2p.hosting ? (
              <code className="lan-code">{p2p.code}</code>
            ) : (
              <code className="lan-addr">{p2p.local}</code>
            )}
            <button className="btn sm" onClick={() => copy(p2p.hosting ? p2p.code : p2p.local, t('Код скопирован'))}>
              {t('Скопировать')}
            </button>
            {p2p.hosting && (
              <button className="btn sm" disabled={busy} onClick={() => void regen()}>
                {t('Новый код')}
              </button>
            )}
          </div>
          {p2p.hosting ? (
            <div className="hint" style={{ marginTop: 8 }}>
              {hostProfile ? (
                <>
                  <div className="row g8">
                    <span>{t('Профиль комнаты: {name}', { name: hostProfile.name })}</span>
                    {hostProfile.id !== id && <button className="btn sm" onClick={selectHost}>{t('Выбрать профиль комнаты')}</button>}
                  </div>
                  {p2p.waiting
                    ? t('Комната создана — код уже можно отправить друзьям. Откройте мир для сети: в игре Esc → «Открыть для сети…».')
                    : t('Мир открыт (порт {p}) — друзья могут заходить.', { p: p2p.port })}
                </>
              ) : p2p.profileId ? (
                <span role="status">{t('Профиль комнаты недоступен. Остановите канал и создайте комнату для другого профиля.')}</span>
              ) : (
                p2p.waiting
                  ? t('Комната создана — код уже можно отправить друзьям. Откройте мир для сети: в игре Esc → «Открыть для сети…».')
                  : t('Мир открыт (порт {p}) — друзья могут заходить.', { p: p2p.port })
              )}
            </div>
          ) : (
            <div className="hint" style={{ marginTop: 8 }}>
              {t('В Minecraft: Сетевая игра → Прямое подключение → добавьте {a}', { a: p2p.local })}
              <br />
              {t('Если хозяин ещё не открыл мир, подключение получится, как только он это сделает.')}
            </div>
          )}

          <div className="room-list">
            <div className="room-head-lb">
              {t('В комнате')}
              {room ? ` · ${room.players.length}` : ''}
            </div>
            {(room?.players ?? []).map((p) => {
              const mine = p.slot === room?.me;
              const owner = p.slot === room?.admin;
              const canMod = room ? p2p.hosting || room.me === room.admin : false;
              return (
                <div className={'room-row' + (mine ? ' me' : '')} key={p.slot}>
                  <span className="room-ava">{(p.name || '?').trim().charAt(0).toUpperCase() || '?'}</span>
                  <span className="room-nm">
                    {p.name || t('Игрок')}
                    {mine && <span className="room-you">{t('вы')}</span>}
                  </span>
                  {owner && <span className="room-owner">{t('владелец')}</span>}
                  <span style={{ flex: 1 }} />
                  {mine && p2p.hosting && !owner && (
                    <button className="btn sm" disabled={busy} onClick={() => void makeAdmin(p.slot)}>
                      {t('Вернуть себе права')}
                    </button>
                  )}
                  {!mine && canMod && (
                    <>
                      {p2p.hosting && !owner && (
                        <button className="btn sm" disabled={busy} onClick={() => void makeAdmin(p.slot)}>
                          {t('Права')}
                        </button>
                      )}
                      <button className="btn sm" disabled={busy} onClick={() => void kick(p.slot)}>
                        {t('Выгнать')}
                      </button>
                    </>
                  )}
                </div>
              );
            })}
            {!room && <div className="hint" style={{ padding: '8px 2px' }}>{t('Ждём игроков…')}</div>}
          </div>
        </div>
      ) : (
        <div className="row g8" style={{ marginTop: 10 }}>
          <button className="btn sm pr with-ico" disabled={busy || roomStatus !== 'confirmed' || !id} onClick={() => void host()}>
            {monet ? <MaterialIcon name="person_add" size={16} /> : <Icon name="coop" size={14} />}
            {busy ? t('Соединяю…') : t('Создать комнату')}
          </button>
          <button className="btn sm with-ico" disabled={busy || roomStatus !== 'confirmed'} onClick={() => setJoin((v) => !v)}>
            {monet ? <MaterialIcon name="person_add" size={16} /> : <Icon name="coop" size={14} />}
            {t('Подключиться по коду')}
          </button>
        </div>
      )}

      {join && !p2p && (
        <div className="row g8" style={{ marginTop: 10 }}>
          <input
            type="text"
            className="lan-in"
            value={code}
            placeholder={t('Введите код друга')}
            onChange={(e) => setCode(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && code.trim() && !busy && roomStatus === 'confirmed') void connect();
            }}
          />
          <button className="btn sm pr with-ico" disabled={busy || roomStatus !== 'confirmed' || !code.trim()} onClick={() => void connect()}>
            {monet ? <MaterialIcon name="person_add" size={16} /> : <Icon name="coop" size={16} />}
            {busy ? t('Соединяю…') : t('Подключиться')}
          </button>
        </div>
      )}

      {(!p2p || share) && (
        <>
          <div className="lan-sep">{t('Через роутер (UPnP)')}</div>
          <div className="row g8" style={{ justifyContent: 'space-between' }}>
            <div className="hint">
              {share
                ? t('Скажите друзьям этот адрес — порт открыт на роутере.')
                : t('Порт откроет сам роутер по UPnP: свой сервер и сторонние программы не нужны.')}
            </div>
            {share ? (
              <button className="btn sm" disabled={busy} onClick={() => void close()}>
                {t('Закрыть доступ')}
              </button>
            ) : (
              <button className="btn sm with-ico" disabled={busy || !id || shareStatus !== 'confirmed'} onClick={() => void open()}>
                {monet ? <MaterialIcon name="person_add" size={16} /> : <Icon name="coop" size={16} />}
                {busy ? t('Открываю…') : t('Открыть доступ')}
              </button>
            )}
          </div>
          {shareStatus === 'unknown' && <div className="row g8" style={{ marginTop: 8 }}>
            <span className="hint" role="status">{t('Не удалось проверить доступ через роутер. Последнее известное состояние не изменено.')}</span>
            <button className="btn sm" disabled={busy} onClick={() => retryShare(n => n + 1)}>{t('Повторить')}</button>
          </div>}
          {share && (
            <div className="row g8" style={{ marginTop: 10 }}>
              <span className="hint">{shareProfile
                ? t('Профиль доступа через роутер: {name}', { name: shareProfile.name })
                : t('Профиль доступа через роутер недоступен.')}</span>
              <code className="lan-addr">{addr}</code>
              <button className="btn sm" disabled={shareStatus !== 'confirmed'} onClick={() => copy(addr, t('Адрес скопирован'))}>
                {t('Скопировать')}
              </button>
              {share.host && <span className="hint">{t('по сети: {a}', { a: share.local })}</span>}
            </div>
          )}
        </>
      )}

      {(['room', 'router'] as const).map(channel => errors[channel] && (
        <div key={channel} className="hint" role="alert" style={{ marginTop: 8, color: '#e0a13f' }}>
          {errors[channel]}
        </div>
      ))}
      {note && (
        <div className="hint" style={{ marginTop: 8, color: '#e0a13f' }}>
          {note}
        </div>
      )}
    </div>
  );
}
