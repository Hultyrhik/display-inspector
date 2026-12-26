# Задача 026: [Тестирование / Фикстуры и Pre-commit] Валидные/невалидные/утекающие тестовые приложения и локальная матрица окружений в `pre-commit`

- **Приоритет:** Наивысший
- **Статус:** Finished
- **Зависимости:** `003`, `004`, `023`, `024`
- **Блокирует:** `010`, `027`, `028`

## Цель
Гарантировать на каждом коммите (`pre-commit` и `./scripts/check.sh`), что `display-inspector` действительно работает во всех доступных на локальном хосте вариантах окружения и корректно различает:
1. **Валидные («здоровые») приложения** (ноль ложных срабатываний на стабильной работе и пилообразном кэшировании);
2. **Утекающие приложения** (курсоры с `bytes == 0`, визуально отрисованные offscreen-пиксмапы, ступенчатые утечки, осиротевшие ресурсы `RetainPermanent` после выхода, унаследованный FD без `FD_CLOEXEC`);
3. **Невалидные / аварийные приложения и сбои окружения** (битые не-UTF-8 метаданные и ANSI-инъекции в `WM_NAME`/`WM_CLASS`, поддельный `_NET_WM_PID=2` как в контейнерах, гонка создания/удаления окон `BadWindow`/`BadValue` с резким обрывом соединения, зависший blackhole-сокет X-сервера, невалидный `DISPLAY`/`XAUTHORITY` и аргументы CLI).

Всё строится по принципам **DRY / KISS**: единый движок тестовых сценариев в `core` (`fixtures.rs`) + единый CLI-вход `display-inspector test-app` переиспользуются в юнит-тестах, локальной матрице `pre-commit`, виртуальном стенде Docker/Podman (`027`), интерактивном `demo-leak` (`010`) и визуальном инспекторе (`028`/`029`).

## Требования

### 1. Единый pure-Rust движок тестовых приложений (`crates/core/src/fixtures.rs`)
Реализовать безопасный, ограниченный по ресурсам (без `unsafe`, с жёсткими лимитами на число объектов и память пиксмапов) набор воспроизводимых тестовых сценариев (`TestAppScenario`):
- **Валидные приложения (контроль 0 ложных срабатываний):**
  - `healthy-steady` — создаёт видимое окно с цветным тестовым паттерном, отрисованный `Pixmap`, `Cursor`, `GC`, удерживает их и корректно освобождает перед выходом (`Normal`, `0` утечек, `0` осиротевших объектов);
  - `healthy-sawtooth` — циклически выделяет и освобождает пиксмапы/курсоры (`+12 / -12`), проверяя, что rolling-floor детектор не даёт ложных тревог на обычном кэше рендера.
- **Утекающие приложения (контроль обнаружения):**
  - `leak-cursor` — монотонно создаёт курсоры без `FreeCursor` (`bytes == 0`) → детектор фиксирует `Growing` / `SuspectedLeak`;
  - `leak-pixmap` — создаёт offscreen `Pixmap` с **уникальными и повторяющимися цветными визуальными паттернами** (пригодны для визуальной инспекции `028`/`029`!) без `FreePixmap` → фиксируется рост `count` и `pixmap_bytes`;
  - `leak-staircase` — ступенчатая утечка пачками с паузами (`Cursor` + `Pixmap` + `GC` + дочерние `Window`);
  - `leak-orphan-retain` — вызывает `SetCloseDownMode(RetainPermanent)`, оставляет пиксмапы/курсоры и завершает процесс → инспектор фиксирует `OrphanedLeak` после выхода, а вспомогательная команда `--cleanup-xid <XID>` чисто освобождает тестовый слот через `KillClient`;
  - `leak-inherited-fd` — моделирует утечку унаследованного FD сокета без `FD_CLOEXEC` (с жёстким таймаутом автозавершения дочернего процесса, чтобы тестовый процесс никогда не зависал).
- **Невалидные / аварийные приложения и fault-сценарии (контроль устойчивости):**
  - `invalid-metadata-spoof` — записывает в `WM_NAME`/`WM_CLASS` невалидный UTF-8, управляющие символы/ANSI-инъекцию (`\x1b[31m`) и поддельный `_NET_WM_PID = 2` (ловушка PID-namespace контейнера) → инспектор отдаёт приоритет `LocalClientPID`, санитизирует текст и не паникует;
  - `invalid-churn-abort` — быстрое создание/удаление окон и пиксмапов (`BadWindow`/`BadValue` во время конвейерного опроса) и резкий разрыв сокета без штатного закрытия;
  - `invalid-blackhole-socket` — тестовый UNIX-сокет, принимающий подключение и не отвечающий → проверка, что `X11Backend` + `TimedStream` возвращают `InspectorError::ServerTimeout` в пределах таймаута без зависания.
- **Защитные лимиты (safety guardrails):**
  - верхний потолок числа создаваемых объектов (`DEFAULT_MAX_OBJECTS = 2000`) и памяти пиксмапов (`DEFAULT_MAX_PIXMAP_BYTES = 64 MiB`), валидация параметров в `TestAppConfig::validate()` с понятными ошибками;
  - генерация понятной диагностической сводки запуска (`PID`, `Client ID`, `Scenario`, созданные/освобождённые объекты, таймстамп до секунды).

### 2. Подкоманды CLI для самопроверки и тестовых фикстур (DRY с будущими `006` и `010`)
- Добавить в `src/cli/mod.rs` компактные CLI-флаги/подкоманды, работающие уже сейчас (без раздувания CLI до задачи `006`):
  - `display-inspector --probe-display [--display <SPEC>] [--debug]` — единичный снимок списка клиентов (`X11Backend::poll_clients`) с таблицей клиентов, счётчиками, вердиктами утечек и полной отладочной сводкой (`server_kind`, `XRes` версия, `poll_duration_ms`, предупреждения);
  - `display-inspector test-app --scenario <NAME> [--display <SPEC>] [--count <N>] [--hold-ms <MS>] [--cleanup-xid <HEX>] [--list]` — запуск любого валидного/утекающего/невалидного тестового приложения из единого бинарника (на базе `core::fixtures`).

### 3. Локальная матрица окружений в `pre-commit` (`scripts/local-matrix.sh`)
- Создать переиспользуемый скрипт `scripts/local-matrix.sh`, интегрированный в `scripts/smoke-run.sh`, `scripts/check.sh` и `.pre-commit-config.yaml` (и в `Makefile` целью `local-matrix`):
  - **Автоматически обнаруживает и проверяет ВСЕ локально доступные на хосте комбинации** (быстро, детерминированно, без сети и без зависимости от Docker-демона):
    1. `headless-0-display`: `env -u DISPLAY -u WAYLAND_DISPLAY -u XAUTHORITY` (`--version`, `--help`, `--debug`, `--system-info --debug`, `--probe-display` с ожидаемой структурированной ошибкой без паники);
    2. `invalid-display-and-xauth`: `DISPLAY=:99999`, повреждённый временный `XAUTHORITY`, неизвестный CLI-флаг, невалидный сценарий `test-app` (проверка чистых кодов возврата и 3-блочных `ErrorReport`);
    3. `host-live-session-readonly`: read-only сбор `--system-info --debug` в текущем окружении хоста (например, Ubuntu 26.04 Wayland или Xorg) без побочных эффектов;
    4. `local-xvfb-full-e2e`: если на хосте установлен `Xvfb` и разрешено создание UNIX-сокетов — поднимает изолированный `Xvfb` на свободном дисплее и прогоняет **валидные (`healthy-steady`, `healthy-sawtooth`), утекающие (`leak-cursor`, `leak-pixmap`, `leak-orphan-retain` + `--cleanup-xid`) и невалидные (`invalid-metadata-spoof`, `invalid-churn-abort`)** приложения против `bin/display-inspector --probe-display`;
    5. `local-xephyr-nested`: если доступны `Xephyr` + `Xvfb` (и сокеты разрешены) — smoke-проверка вложенного X-сервера;
    6. `local-xorg-dummy`: если доступны `Xorg` + `dummy_drv.so` (и права/сокеты позволяют) — smoke-проверка реального Xorg с dummy-драйвером;
    7. `local-xvnc`: если доступен `Xvnc` — smoke-проверка VNC X-сервера;
    8. `local-wayland-headless`: если доступен headless Wayland-композитор (`weston` / `labwc` / `cage` / `sway`) — smoke-проверка Wayland (+ `Xwayland`) окружения;
    9. `headless-cli-only-build`: проверка сборки и тестов `--no-default-features` (подтверждение автономности CLI без GUI).
  - Выводит наглядную таблицу матрицы (`Variant | Status | Duration | Details / Debug`) с тремя понятными статусами:
    - `PASS` — реально запущено и проверено;
    - `SKIP` — отсутствует инструмент на хосте или песочница блокирует bind UNIX-сокета (с точной подсказкой, какой пакет поставить или какую команду `scripts/virtual-lab.sh` запустить);
    - `FAIL` — немедленный провал `pre-commit` с полным диагностическим выводом.
  - Поддерживает строгий режим `DISPLAY_INSPECTOR_REQUIRE_XVFB=1` (для CI, где `Xvfb` обязан отработать без `SKIP`).

## Тестирование и критерии приёмки
- [x] Юнит-тесты в `crates/core/src/fixtures.rs` покрывают парсинг/валидацию всех сценариев, лимиты безопасности, генерацию визуальных паттернов пиксмапов, санитизацию метаданных и сценарии на `MockBackend` (здоровые, пилообразный кэш, утечки, осиротевшие, невалидные).
- [x] Интеграционные тесты (`crates/core/tests/fixtures_e2e.rs`) проверяют blackhole-сокет (`ServerTimeout`) и (при доступности сокетов + `Xvfb`) все валидные, утекающие и невалидные сценарии на реальном `Xvfb`.
- [x] `./scripts/local-matrix.sh` запускается в `pre-commit` / `./scripts/check.sh`, печатает сводную таблицу по всем локальным комбинациям хоста и проходит `shellcheck`.
- [x] `./scripts/check.sh` и `pre-commit run --all-files` проходят на 100% без предупреждений.

## Итоги реализации и заметки
- **Движок тестовых приложений (`crates/core/src/fixtures.rs`):** реализованы 10 сценариев в 3 категориях (`Valid`: `healthy-steady`, `healthy-sawtooth`; `Leaking`: `leak-cursor`, `leak-pixmap`, `leak-staircase`, `leak-orphan-retain`, `leak-inherited-fd`; `InvalidFault`: `invalid-metadata-spoof`, `invalid-churn-abort`, `invalid-blackhole-socket`) с защитными лимитами (`DEFAULT_MAX_OBJECTS = 2000`, `DEFAULT_MAX_PIXMAP_BYTES = 64 MiB`, `DEFAULT_MAX_HOLD_MS = 60_000`), генератором визуальных BGRA-паттернов и санитизацией ANSI/control символов `sanitize_display_text`.
- **Прямой UNIX-сокет в `X11Backend` (`crates/core/src/backend.rs`):** добавлена поддержка `unix:/path/to/socket`, позволившая детерминированно проверять `ServerTimeout` на реальном blackhole UNIX-сокете (и инспектировать примонтированные сокеты контейнеров).
- **CLI и локальная матрица (`src/cli/mod.rs`, `scripts/local-matrix.sh`, `scripts/smoke-run.sh`, `Makefile`):** добавлены `--probe-display` и `test-app` (`--list`, `--scenario`, `--cleanup-xid`), интегрирована локальная матрица окружений (headless 0-display, invalid display/XAUTHORITY/blackhole, host live session, Xvfb E2E, Xephyr nested, Xorg dummy, Xvnc, headless Wayland).
- **Верификация (2026-12-26):** `./scripts/check.sh` — PASS (8/8 шагов, 54 теста, `shellcheck` на всех 7 скриптах, матрица локального хоста PASS=3, SKIP=5, FAIL=0).
