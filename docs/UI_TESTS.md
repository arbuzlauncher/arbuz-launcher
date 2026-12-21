# Smoke-проверка интерфейса

Тест открывает реальное React-приложение на 960×600 (минимальный размер окна), но подменяет команды Tauri. Не запускает Minecraft, не меняет профили или аккаунты и не использует внешние провайдеры. Chromium блокирует все HTTP-запросы кроме локального адреса Vite.

1. Установите зависимости проекта: `pnpm install --frozen-lockfile`.
2. В первом терминале запустите `pnpm dev` и оставьте его открытым (порт 1420).
3. В отдельном окружении Python 3 выполните `python -m pip install playwright` и `python -m playwright install chromium`.
4. Из корня репозитория запустите `python scripts/test-ui-smoke.py`.

Для установленного Chromium вместо загрузки браузера передайте `--chromium <путь>`. Если dev-сервер запущен с другим портом, укажите, например, `--url http://127.0.0.1:1446`.

Дополнительно можно проверить разбиение **готовой сборки**: запустите `pnpm build`, затем `pnpm preview` в другом терминале, и передайте тесту `--preview http://127.0.0.1:4173`. Английский интерфейс должен загрузить только основной JS, немецкий дополнительно одну таблицу перевода, а JS настроек должен запрашиваться только при переходе в настройки.

Тест не заменяет проверку нативной сборки в WebView2/WebKitGTK/WKWebView и не проверяет работу реального IPC.


Проверка очереди команд и записи настроек запускается на готовой сборке
командой `python scripts/test-frontend-ipc.py`. При использовании установленного
Chromium передайте путь в переменной `FRONTEND_CHROMIUM`. Эта проверка также
полностью подменяет команды Tauri, в том числе вход и запуск игры.


Аудит профилей, настроек и диагностики: после `pnpm build` запустите
`python scripts/test-ui-audit.py` (та же переменная `FRONTEND_CHROMIUM`).
Сценарии открывают настоящий собранный интерфейс с локальными заглушками IPC.
Проверяются позднее/неудачное чтение настроек и отчётов, смена профиля,
история, обновление аватара, первый запуск, доступ с клавиатуры и получатель
ИИ-отчёта. Никакие реальные аккаунты или внешние службы не используются.


Полный локальный прогон совпадает с задачей Chromium в CI: запустите
`pnpm dev` на порту 1420, соберите фронтенд (`pnpm build`), запустите
`pnpm exec vite preview --port 4173` в отдельном терминале и выполните
`python scripts/test-all-ui.py`. Можно задать `FRONTEND_CHROMIUM`.
Включены настройки запуска, аккаунты, миры, обновление и операции с профилями.
Обычная сборка Rust также проверяется отдельно от `cfg(test)`:
`cargo check --locked --manifest-path src-tauri/Cargo.toml`.

### Built-in themes and Home appearance

After `pnpm build`, run `python3 scripts/test-theme-ui.py` with the same
Chromium/Playwright setup as the other production tests. Add
`--screenshots /path/to/output` for screenshots of all three themes at
1440 × 850 using local fixture data. The test also covers 960 × 600 layout,
theme/reload and profile appearance persistence, scope outside Home,
custom-palette preservation, and an appearance-save retry.
