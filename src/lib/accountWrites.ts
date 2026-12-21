// Both the selector and the native-exit handshake use this queue. It is
// independent of the store: the queued write can flush config without ever
// waiting on itself.
let tail: Promise<unknown> = Promise.resolve();
const pending = new Set<Promise<unknown>>();

export function queueAccountWrite<T>(run: () => Promise<T>): Promise<T> {
  const write = tail.then(run);
  pending.add(write);
  tail = write.then(() => { pending.delete(write); }, () => { pending.delete(write); });
  return write;
}

export function hasPendingAccountWrites(): boolean {
  return pending.size !== 0;
}

export async function flushAccountWrites(): Promise<void> {
  while (pending.size) await Promise.all([...pending]);
}
