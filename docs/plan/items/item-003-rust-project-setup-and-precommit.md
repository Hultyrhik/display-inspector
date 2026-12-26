# Задача 003: [Инфраструктура / Фундамент] Каркас Rust, bootstrap среды, строгие линтеры, базовый `InspectorError`, `tracing`-буфер и i18n-ключи

- **Приоритет:** Критический
- **Статус:** Finished
- **Зависимости:** `002`

## Цель
Заложить промышленный фундамент Rust-проекта по принципам **DRY** и **KISS** (изолированное ядро `core` + тонкие фронтенды `cli` и `gui` в одном бинарнике), автоматизировать подготовку среды разработчика, включить строгие проверки компилятора и `pre-commit`, а также **сразу создать сквозные базовые модули ошибок, безопасного логирования и ключей локализации**, чтобы последующие задачи (`004`–`022`) писались единообразно без повторного рефакторинга.

## Требования

### 1. Подготовка инструментария и структура Rust-проекта (DRY / KISS)
- **Скрипт подготовки среды `scripts/bootstrap-dev.sh`:**
  - идемпотентно проверяет наличие `rustc`, `cargo`, `rustfmt`, `clippy`, а также системных инструментов разработки/тестирования (`dpkg-deb`, `Xvfb`, `pre-commit`, `shellcheck`) и при отсутствии выводит точные команды установки (или устанавливает `rustup` в пользовательское окружение по подтверждению/флагу), исключая блокировки на чистых машинах Ubuntu 24/26 и Astra Linux.
- **Строгое разделение слоёв (согласно ADR из `002`):**
  - `core` (модель данных, `DisplayBackend`, `SessionController`, детектор утечек, история, экспорт, ошибки, i18n, лог-буфер) — **никаких зависимостей от `ratatui`, `crossterm`, `egui`, `winit`, `clap`**;
  - `cli` (парсинг аргументов, TUI, текстовый вывод);
  - `gui` (графический режим за feature-флагом по умолчанию `default = ["gui"]`, собираемый в **единый бинарник** `display-inspector`).
- **Настройки `Cargo.toml` и профилей сборки:**
  - техническая версия `0.1.0` + макрос/функция `app_version()`, читающая `option_env!("DISPLAY_INSPECTOR_VERSION")` с fallback на `env!("CARGO_PKG_VERSION")` (чтобы CI в задаче `008` мог чисто инжектить релизную версию `0.1`, `0.2`, … без грязных коммитов в `main`);
  - компактный и быстрый `release`-профиль (`lto = "thin"` или `"fat"`, `codegen-units = 1`, `strip = "symbols"`, `overflow-checks = true` для защиты от переполнений счётчиков);
  - фиксация MSRV и `rust-toolchain.toml` (`rustfmt`, `clippy`).

### 2. Сквозной фундамент надёжности (закладывается до UI и сборщика!)
Чтобы избежать переписывания кода на этапах `019` и `020`, реализовать в `core` три компактных базовых модуля:
1. **Единый каркас ошибок `InspectorError` и `ErrorReport`:**
   - каждый вариант ошибки возвращает структурированную тройку: **«Что произошло»** (`summary`), **«Вероятная причина»** (`probable_cause`), **«Как исправить»** (`remediation_steps`) + опциональную техническую деталь для `--debug`;
   - готовые базовые категории (подключение к дисплею, права/`XAUTHORITY`, таймаут сервера, отсутствие расширения, ввод-вывод/экспорт, конфигурация, непредвиденный сбой).
2. **Безопасное логирование `tracing` в кольцевой буфер (`DebugLogBuffer`):**
   - кастомный лёгкий слой/subscriber `tracing`, сохраняющий последние `N` (например, `1000`) диагностических событий с таймстампами до секунды в потокобезопасный кольцевой буфер в памяти (и опционально в файл `--log-file <PATH>`);
   - **гарантия для TUI:** внутренние предупреждения и debug-события никогда не пишутся бесконтрольно в `stderr` поверх активного экрана терминала, а отображаются в панели `Debug Info` CLI и GUI!
3. **Лёгкий типобезопасный каркас локализации (`i18n`):**
   - перечисление `Language { En, Ru }` (с автоопределением по `LC_ALL` / `LC_MESSAGES` / `LANG`) и компактная функция/словарь перевода по типизированным ключам `TextKey`, чтобы все сообщения в `004`–`022` сразу заводились через ключи, а задача `019` лишь расширила пользовательские настройки и переключатель на лету.

### 3. Максимально строгий контроль качества и Pre-commit
- **Строгие линтеры в `Cargo.toml` (`[lints.rust]`, `[lints.clippy]`):**
  - запрет `unwrap_used` и `expect_used` в рабочем коде `core` (разрешены только в тестах или с явным обоснованием инварианта);
  - `unsafe_code = "deny"` в `core` и `cli` (любой точечный `unsafe`, например для `dlopen`/сигналов, изолируется в отдельном минимальном модуле с комментарием `// SAFETY:`);
  - полезные проверки `clippy::all`, `clippy::checked_conversions`, `clippy::undocumented_unsafe_blocks`.
- **Единый скрипт проверок `scripts/check.sh`, `.pre-commit-config.yaml` и `Makefile`:**
  - цели `Makefile`: `check`, `fmt`, `lint`, `test`, `build`, `deb`, `install-hooks`;
  - `scripts/check.sh` запускает:
    1. `cargo fmt --all -- --check`;
    2. `cargo clippy --all-targets --all-features -- -D warnings`;
    3. `cargo clippy --all-targets --no-default-features -- -D warnings` (гарантия, что headless-сборка без feature `gui` тоже всегда компилируется чисто!);
    4. `cargo test --all-targets --all-features`;
    5. гигиену файлов (проверка отсутствия конфликтов слияния, trailing whitespace, EOF newline, валидность `.toml`/`.yml`/`.json` и валидность относительных ссылок в `docs/` и `README.md`);
    6. `shellcheck` для `scripts/*.sh` (если доступен в системе);
  - fallback-установка git-хука через `.githooks/pre-commit` (`git config core.hooksPath .githooks`), если Python-утилита `pre-commit` не установлена локально!

### 4. Гигиена репозитория
- Обновить `.gitignore`: исключить `.agents/tmp/`, `*.deb`, `*.changes`, `*.buildinfo`, `dist/`, `*.tar.gz` артефакты сборки, временные файлы экспорта и логи.

## Критерии приёмки
- [x] Каркас Rust-проекта собирается с `--all-features` и с `--no-default-features` без единого предупреждения.
- [x] Юнит-тесты покрывают форматирование 3-блочного `ErrorReport`, кольцевой `DebugLogBuffer`, выбор языка `Language` (RU/EN) и `app_version()`.
- [x] `scripts/bootstrap-dev.sh`, `scripts/check.sh`, `.pre-commit-config.yaml`, `.githooks/pre-commit` и `Makefile` созданы, исполняемы и проходят на 100%.
- [x] `.gitignore` обновлён, а протокол `.agents/skills/complete/SKILL.md` согласован с `./scripts/check.sh`.

## Проверка
- Выполнить `./scripts/check.sh` (или `make check`) — код возврата `0`.
- Выполнить `pre-commit run --all-files` (или `.githooks/pre-commit`) и убедиться в прохождении всех проверок.

## Итоги реализации и заметки
- **Структура workspace (ADR-001):**
  - Корневой пакет `display-inspector` (`Cargo.toml`, `version = "0.1.0"`, `edition = "2021"`, `rust-version = "1.82"`, `default = ["gui"]`, `gui = []`) содержит тонкие оболочки `src/main.rs`, `src/cli/mod.rs` и `src/gui/mod.rs` (`#[cfg(feature = "gui")]`).
  - Отдельный крейт `display-inspector-core` (`crates/core/Cargo.toml`) не имеет UI-зависимостей (только `thiserror` и `tracing` с `default-features = false, features = ["std"]`).
- **Инжект версии (ADR-007):** `display_inspector_core::app_version()` читает `option_env!("DISPLAY_INSPECTOR_VERSION")` с fallback на `CARGO_PKG_VERSION` через чистый хелпер `resolve_version`.
- **Сквозной фундамент надёжности (ADR-006):**
  - `crates/core/src/error.rs`: `ErrorCode`, `InspectorError`, `ErrorReport::format_human` (3 блока: что произошло / вероятная причина / как исправить + опциональная техническая деталь).
  - `crates/core/src/logging.rs`: потокобезопасный `DebugLogBuffer` (по умолчанию 1000 событий, newest-first, опциональный `--log-file`) и лёгкий `RingLogSubscriber` для `tracing` без записи в `stdout`/`stderr`.
  - `crates/core/src/i18n.rs`: `Language::{En, Ru}` с POSIX-приоритетом `LC_ALL` → `LC_MESSAGES` → `LANG` и исчерпывающим словарём `TextKey`.
- **Строгие линтеры и профиль release:** `[workspace.lints.rust] unsafe_code = "deny"`, `[workspace.lints.clippy] all = "warn", unwrap_used = "deny", expect_used = "deny", checked_conversions = "warn", undocumented_unsafe_blocks = "deny"`; в `clippy.toml` включены `allow-unwrap-in-tests` и `allow-expect-in-tests`.
- **Проверенные команды (2026-12-26):**
  - `./scripts/check.sh` — PASS (`cargo fmt --check`, `cargo clippy --all-features`, `cargo clippy --no-default-features`, 15/15 unit-тестов, гигиена файлов/TOML/JSON/YAML/ссылок, `shellcheck` на 4 скриптах).
  - `pre-commit run --all-files` — PASS.
  - `./scripts/bootstrap-dev.sh` — PASS.
  - Исправлены ранее существовавшие мелочи гигиены: trailing whitespace в `LICENSE` (строка 3) и лишняя пустая строка в конце `.agents/skills/complete/SKILL.md`.
