# Задача 003: [Инфраструктура / Качество] Инициализация Rust-проекта, pre-commit хуки, проверки качества и адаптация `/complete`

- **Приоритет:** Критический
- **Статус:** Not finished
- **Зависимости:** `002`

## Цель
Подготовить чистый, масштабируемый каркас Rust-проекта по принципам **DRY** и **KISS** (единое ядро + CLI + GUI в одном бинарнике), настроить полноценный **pre-commit** с детальными проверками и тестами, а также актуализировать `.agents/skills/complete/SKILL.md` под Rust-стек этого репозитория.

## Требования
1. **Структура Rust-проекта (DRY / KISS):**
   - Организовать проект с чётким разделением слоёв (workspace или единый crate с `src/lib.rs` + `src/main.rs` согласно ADR из задачи `002`):
     - `core` (модель данных, абстракция бэкенда оконного сервера, детектор утечек, буфер истории, экспорт);
     - `cli` (аргументы, табличный и интерактивный TUI-вывод);
     - `gui` (графический интерфейс, подключаемый feature-флагом по умолчанию `default = ["gui"]` для возможности сборки и headless-варианта при необходимости, но поставляемый **единым бинарником**).
   - Настроить `Cargo.toml` с начальной версией `0.1.0` (или синхронизируемой схемой `0.1`, зафиксированной в `002`/`008`), метаданными пакета, оптимизированным release-профилем (`lto`, `strip`, `codegen-units = 1` для компактного единого бинарника) и строгими lint-настройками (`[lints.rust]`, `[lints.clippy]`).
   - Проверить наличие `rustup`/`rustc`/`cargo` в локальной среде (при необходимости зафиксировать инструкции и MSRV в `rust-toolchain.toml` или `Cargo.toml`).

2. **Pre-commit с полными и детальными проверками:**
   - Создать `.pre-commit-config.yaml` и единый скрипт проверок `scripts/check.sh` (и `Makefile` с целями `check`, `fmt`, `lint`, `test`, `build`, `install-hooks`), чтобы локальный запуск, pre-commit и GitHub Actions выполняли **один и тот же набор проверок** (DRY).
   - Включить проверки:
     - **Rust-форматирование:** `cargo fmt --all -- --check`;
     - **Статический анализ (максимально строгий):** `cargo clippy --all-targets --all-features -- -D warnings` (включая полезные педантичные проверки без ложного шума);
     - **Компиляция и тесты:** `cargo test --all-targets --all-features` (unit + doc-tests);
     - **Проверка конфигурации и файлов:** `trailing-whitespace`, `end-of-file-fixer`, `check-yaml`, `check-toml`, `check-json`, `check-merge-conflict`, `check-added-large-files`, `mixed-line-ending`;
     - **Проверка shell-скриптов:** `shellcheck` (если установлен, с корректной обработкой окружения);
     - **Проверка безопасности / зависимостей (опционально при наличии сети/тулзов):** `cargo audit` / `cargo deny` (отдельный stage `manual` или CI-шаг, чтобы не ломать офлайн-коммиты).
   - Подготовить установку и проверку работы хуков (`pre-commit install` или fallback на `.githooks` / `core.hooksPath`, если `pre-commit` не установлен — всё задокументировано).

3. **Гигиена репозитория:**
   - Обновить `.gitignore`: добавить `.agents/tmp/`, `*.deb`, `*.changes`, `*.buildinfo`, `dist/`, временные файлы экспорта и логи.
   - Добавить базовые smoke-тесты, подтверждающие сборку и работу тестового раннера.

4. **Адаптация скилла `/complete`:**
   - Обновить раздел `4.1 Run Full Pre-Commit Quality Checks` в `.agents/skills/complete/SKILL.md`: заменить унаследованные команды Python (`ruff`, `pyright`, `src/scripts/check_runner.py`) на актуальную команду проверок этого Rust-репозитория (`./scripts/check.sh` / `pre-commit run`).

## Критерии приёмки
- [ ] Каркас Rust-проекта собирается без предупреждений (`cargo build`, `cargo test`).
- [ ] `.pre-commit-config.yaml` и `scripts/check.sh` созданы, исполняемы и проходят на 100% без ошибок.
- [ ] `Makefile` предоставляет простые и понятные команды (`make check`, `make test`, `make fmt`, `make lint`, `make install-hooks`).
- [ ] `.gitignore` исключает `.agents/tmp/` и артефакты сборки/пакетов.
- [ ] `.agents/skills/complete/SKILL.md` обновлён под Rust-проверки.

## Проверка
- Выполнить `./scripts/check.sh` (или `make check`) — код возврата `0`.
- Выполнить `pre-commit run --all-files` (если `pre-commit` доступен) и убедиться в прохождении всех хуков.
