// Запуск и остановка профилей игры.
import { api } from "./api";
import { EMPTY_LOG } from "./log-buffer";
import { flushAccountWrites, hasPendingAccountWrites } from "./accountWrites";
import { t } from "./i18n";
import { askConfirm, flushGameLogs, flushInstance, flushLaunchConfig, hasPendingInstanceWrites, hasPendingLaunchConfig, useStore } from "../store";

interface LaunchAttempt {
  session: number;
  dispatched: boolean;
  ready: boolean;
  cancelled: boolean;
  stopSent: boolean;
}

const attempts = new Map<string, LaunchAttempt>();
let nextSession = 0;

/** Number sent back with lifecycle events; ignore stale delivery from an old run. */
export function currentLaunchEvent(id: string, session?: number | null): boolean {
  return session == null || useStore.getState().launchSessions[id] === session;
}

function setStopping(id: string, value: boolean) {
  const st = useStore.getState();
  const stopping = { ...st.stopping };
  if (value) stopping[id] = true;
  else delete stopping[id];
  st.set({ stopping });
}

/** Идёт ли процесс игры для профиля (запускается или уже запущен). */
export function isRunning(
  s: { running: Record<string, number>; live: Record<string, boolean> },
  id: string,
): boolean {
  return attempts.has(id) || s.live[id] === true || s.running[id] !== undefined;
}

/** Same membership as isRunning, independent of individual percentages. */
export function activeLaunchIds(s: Parameters<typeof isRunning>[0]): Set<string> {
  const ids = new Set(attempts.keys());
  for (const id of Object.keys(s.running)) ids.add(id);
  for (const id of Object.keys(s.live)) if (s.live[id]) ids.add(id);
  return ids;
}

/** Текст этапа запуска по проценту готовности. */
export function stat(p: number): string {
  return p < 30
    ? t("Проверка файлов игры…")
    : p < 65
      ? t("Загрузка библиотек…")
      : p < 90
        ? t("Скачивание ассетов…")
        : t("Запуск Java…");
}

async function stopProfile(id: string) {
  const attempt = attempts.get(id);
  if (attempt) {
    attempt.cancelled = true;
    if (!useStore.getState().stopping[id]) setStopping(id, true);
    if (!attempt.dispatched || !attempt.ready || attempt.stopSent) return;
    attempt.stopSent = true;
  }
  try {
    await api.stopInstance(id);
  } catch (e) {
    if (attempts.get(id) !== attempt) return;
    if (attempt) {
      attempt.stopSent = false;
      attempt.cancelled = false;
      setStopping(id, false);
    }
    useStore.getState().toastMsg(String(e));
  }
}

/** Backend has reserved the kill channel, so a queued Stop cannot be lost. */
export function markLaunchReady(id: string, session?: number | null) {
  const attempt = attempts.get(id);
  if (!attempt || !attempt.dispatched || (session != null && attempt.session !== session)) return;
  attempt.ready = true;
  if (attempt.cancelled) void stopProfile(id);
}

/** Toggle used only by buttons whose label is Play/Stop. */
export async function playInstance(
  id: string,
  world: string | null = null,
  server: string | null = null,
): Promise<void> {
  if (isRunning(useStore.getState(), id)) return stopProfile(id);
  return startProfile(id, world, server);
}

/** Explicit launch actions (world, server, benchmark) never turn into Stop. */
export async function startProfile(
  id: string,
  world: string | null = null,
  server: string | null = null,
  benchmark = false,
): Promise<void> {
  await launch(id, world, server, benchmark, false);
}

async function launch(
  id: string,
  world: string | null,
  server: string | null,
  benchmark: boolean,
  scannerConfirmed: boolean,
): Promise<void> {
  if (isRunning(useStore.getState(), id)) return;
  flushGameLogs();
  const st = useStore.getState();
  const attempt = { session: ++nextSession, dispatched: false, ready: false, cancelled: false, stopSent: false };
  attempts.set(id, attempt);
  const completed = st.logs[id];
  st.set({
    running: { ...st.running, [id]: 0 },
    launchSessions: { ...st.launchSessions, [id]: attempt.session },
    logs: { ...st.logs, [id]: EMPTY_LOG },
    previousLogs: completed?.length ? { ...st.previousLogs, [id]: completed } : st.previousLogs,
  });
  let reserved = false;
  let error: unknown;
  const flushInputs = () => Promise.all([flushLaunchConfig(), flushInstance(id), flushAccountWrites()]);
  const inputsPending = () => hasPendingLaunchConfig() || hasPendingInstanceWrites(id) || hasPendingAccountWrites();
  try {
    // Include account writes that were already requested when the user clicked.
    // If they fail, this attempt must not silently use the previous identity.
    do { await flushInputs(); } while (!attempt.cancelled && inputsPending());
    if (!attempt.cancelled && benchmark) {
      await api.benchmarkStart(id, world);
      reserved = true;
    }
    if (!attempt.cancelled) {
      // All three inputs can change while reserving a benchmark or waiting
      // for another queue. Recheck them together in the dispatch turn.
      do { await flushInputs(); } while (!attempt.cancelled && inputsPending());
    }
    if (!attempt.cancelled) {
      attempt.dispatched = true;
      await api.launchInstance(id, world, server, scannerConfirmed, attempt.session);
    }
  } catch (e) {
    error = e;
  } finally {
    if (reserved) {
      // Does not cancel a running sample or a reservation for another profile.
      await api.benchmarkCancel(id).catch((e) => useStore.getState().toastMsg(String(e)));
    }
    attempts.delete(id);
    const s = useStore.getState();
    const running = { ...s.running };
    const live = { ...s.live };
    const stopping = { ...s.stopping };
    delete running[id];
    delete live[id];
    delete stopping[id];
    s.set({ running, live, stopping });
  }

  if (error === undefined || attempt.cancelled) return;
  const msg = String(error);
  if (scannerConfirmed || !msg.startsWith("Запуск остановлен сканером модов")) {
    useStore.getState().toastMsg(msg);
    return;
  }
  const settings = useStore.getState();
  const mode = settings.instances.find((i) => i.id === id)?.scannerMode || settings.config.scannerMode;
  if (mode === "paranoid") {
    settings.toastMsg(msg);
    return;
  }
  const ok = await askConfirm({
    title: t("Сканер нашёл подозрительные признаки"),
    text: msg + "\n\n" + t("Список причин — во вкладке «Безопасность» профиля. Запустить всё равно?"),
    yes: t("Запустить всё равно"),
    no: t("Отмена"),
    danger: true,
  });
  if (ok) await launch(id, world, server, benchmark, true);
}
