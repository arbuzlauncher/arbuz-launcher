/** Classify the launcher prefix or Minecraft's [time] [thread/LEVEL]: prefix.
 * Don't treat severity-looking text in the body as a new prefix. */
export function gameLogLevel(line: string): 'info' | 'warn' | 'error' {
  const match = /^\s*(?:\[(?:\d{4}-\d{2}-\d{2}[ T])?\d{2}:\d{2}:\d{2}(?:[.,]\d+)?\]\s*)?\[(?:[^\]\r\n]+?\/)?(TRACE|DEBUG|INFO|WARN(?:ING)?|ERROR|SEVERE|FATAL)\]/i.exec(line);
  if (match) {
    const level = match[1].toUpperCase();
    if (level === 'WARN' || level === 'WARNING') return 'warn';
    return level === 'ERROR' || level === 'SEVERE' || level === 'FATAL' ? 'error' : 'info';
  }
  // Multiline Java exception output often has no timestamp or level on each line.
  return /^\s*(?:at\s+[\w.$/]+\.[\w$<>]+\(|Caused by:|Suppressed:|\.\.\. \d+ more\b|(?:[\w.$]+\.)?[\w$]*(?:Exception|Error)(?::|$))/.test(line)
    ? 'error' : 'info';
}
