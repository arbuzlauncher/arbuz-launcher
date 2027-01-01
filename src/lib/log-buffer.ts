/** Immutable blocks let both consoles reuse the middle of a moving log tail. */
export interface LogBlock {
  start: number;
  lines: string[];
  /** Original positions for a filtered, potentially non-contiguous view. */
  positions?: number[];
}

export interface GameLog {
  length: number;
  blocks: LogBlock[];
}

export const EMPTY_LOG: GameLog = { length: 0, blocks: [] };
export const MAX_LOG_LINES = 2000;
const BLOCK_SIZE = 64;

/** Evicting a prefix keeps the remaining rows in the same React subtree. */
export function blockKey(block: LogBlock): number {
  return Math.floor(block.start / BLOCK_SIZE);
}

export function appendLog(prev: GameLog, batch: string[], limit = MAX_LOG_LINES): GameLog {
  if (!batch.length) return prev;
  const blocks = prev.blocks.slice();
  const last = blocks[blocks.length - 1];
  const end = last ? last.start + last.lines.length : 0;
  let i = 0;
  if (last && end % BLOCK_SIZE) {
    i = Math.min(BLOCK_SIZE - end % BLOCK_SIZE, batch.length);
    blocks[blocks.length - 1] = { start: last.start, lines: last.lines.concat(batch.slice(0, i)) };
  }
  for (; i < batch.length; i += BLOCK_SIZE) {
    blocks.push({ start: end + i, lines: batch.slice(i, i + BLOCK_SIZE) });
  }
  return logTail({ length: prev.length + batch.length, blocks }, limit);
}

/** Keep the last matching lines, including a partial first block. */
export function logTail(log: GameLog, limit: number): GameLog {
  if (log.length <= limit) return log;
  if (limit <= 0) return EMPTY_LOG;
  let drop = log.length - limit;
  let i = 0;
  while (drop >= log.blocks[i].lines.length) drop -= log.blocks[i++].lines.length;
  const blocks = log.blocks.slice(i);
  if (drop) {
    const first = blocks[0];
    blocks[0] = {
      start: first.positions?.[drop] ?? first.start + drop,
      lines: first.lines.slice(drop),
      positions: first.positions?.slice(drop),
    };
  }
  return { length: limit, blocks };
}

export function logText(log: GameLog): string {
  return log.blocks.map(block => block.lines.join('\n')).join('\n');
}
