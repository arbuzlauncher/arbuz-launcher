import { memo, useMemo } from 'react';
import { gameLogLevel } from '../lib/game-log';
import { blockKey, logTail, type GameLog, type LogBlock } from '../lib/log-buffer';

export type Level = 'all' | ReturnType<typeof gameLogLevel>;
type Summary = { warn: number; error: number; visible: LogBlock };

/** A filter lives as long as its query. Only reclassify blocks changed by
 * appends or eviction, even when the 2,000-line tail is already full. */
export function useLogFilter(search: string, level: Level = 'all', limit = Infinity) {
  const needle = search.trim().toLowerCase();
  return useMemo(() => {
    const cache = new WeakMap<LogBlock, Summary>();
    function summarize(block: LogBlock): Summary {
      const known = cache.get(block);
      if (known) return known;
      let warn = 0;
      let error = 0;
      const positions = level === 'all' && !needle ? undefined : [] as number[];
      for (let i = 0; i < block.lines.length; i++) {
        const line = block.lines[i];
        const severity = gameLogLevel(line);
        if (severity === 'warn') warn++;
        if (severity === 'error') error++;
        if (positions && (level === 'all' || level === severity) && (!needle || line.toLowerCase().includes(needle))) {
          positions.push(block.start + i);
        }
      }
      const visible = !positions || positions.length === block.lines.length ? block : {
        start: block.start, positions, lines: positions.map(n => block.lines[n - block.start]),
      };
      const result = { warn, error, visible };
      cache.set(block, result);
      return result;
    }
    return (log: GameLog) => {
      let warn = 0;
      let error = 0;
      let length = 0;
      const blocks: LogBlock[] = [];
      for (const block of log.blocks) {
        const summary = summarize(block);
        warn += summary.warn;
        error += summary.error;
        if (summary.visible.lines.length) {
          blocks.push(summary.visible);
          length += summary.visible.lines.length;
        }
      }
      return { warn, error, shown: logTail({ blocks, length }, limit) };
    };
  }, [needle, level, limit]);
}

type Inspect = (cls: string) => void;

const Lines = memo(function Lines({ block, inspect }: { block: LogBlock; inspect?: Inspect }) {
  return <>{block.lines.map((line, i) => {
    const level = gameLogLevel(line);
    const cls = inspect ? classOf(line) : null;
    const severity = level === 'error' ? ' err' : level === 'warn' ? ' warn' : '';
    return (
      <div
        key={block.positions?.[i] ?? block.start + i}
        className={'con-line' + severity + (cls ? ' con-frame' : '')}
        onClick={cls && inspect ? () => inspect(cls) : undefined}
      >
        {line || ' '}
      </div>
    );
  })}</>;
});

export function LogLines({ log, inspect }: { log: GameLog; inspect?: Inspect }) {
  return <>{log.blocks.map(block => <Lines key={blockKey(block)} block={block} inspect={inspect} />)}</>;
}

/** Класс из строки стектрейса `at com.example.Foo.bar(Foo.java:1)`. */
function classOf(line: string): string | null {
  // The capture ends before the method. Java 9+ can prefix a frame with
  // a module or class-loader name (for example app//com.example.Foo.run).
  return /\bat\s+(?:[^\s(]*\/)?([\p{L}\p{M}\p{N}.$_]+)\.[\p{L}\p{M}\p{N}$_<>]+\(/u.exec(line)?.[1] ?? null;
}
