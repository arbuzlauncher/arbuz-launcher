// Кроссплатформенный запуск тестов Rust: pnpm test.
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const dataDir = mkdtempSync(join(tmpdir(), 'arbuz-test-'));
try {
  const result = spawnSync('cargo', ['test', '--locked', '--lib', '--manifest-path', 'src-tauri/Cargo.toml'], {
    env: { ...process.env, ARBUZ_DATA_DIR: dataDir },
    stdio: 'inherit',
    shell: process.platform === 'win32',
  });
  if (result.error) console.error(result.error.message);
  process.exitCode = result.status ?? 1;
} finally {
  rmSync(dataDir, { recursive: true, force: true });
}
