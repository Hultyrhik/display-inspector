# Задача 023: [Инфраструктура / Pre-commit] Стадия компиляции, единый каталог последнего бинарника (в `.gitignore`) и smoke-прогон в pre-commit

- **Приоритет:** Наивысший
- **Статус:** Finished
- **Зависимости:** `003`

## Цель
Сделать каждый `pre-commit` и локальную сборку максимально полезными, предсказуемыми и надёжными (DRY / KISS):
1. Добавить выделенный скрипт и стадию компиляции бинарника `display-inspector`, сохраняющую **самый свежий собранный бинарник** в единый каталог `bin/display-inspector` с **атомарной перезаписью** при каждой новой компиляции.
2. Исключить каталог `bin/` из git через `.gitignore` (и автоматически проверять, что бинарник никогда не попадает в индекс git).
3. Добавить в `pre-commit` (и `./scripts/check.sh`) стадию **smoke-запуска** только что собранного бинарника `bin/display-inspector` с проверкой базовых CLI-сценариев, кодов возврата, отсутствия паник и читаемого отладочного вывода.

## Требования

### 1. Единый каталог последнего бинарника `bin/` (не в git, атомарное обновление)
- Добавить `bin/` в `.gitignore` (с понятным комментарием — каталог хранения самого свежего локально собранного бинарника).
- Создать переиспользуемый скрипт `scripts/build-latest.sh` (DRY — используется и в `pre-commit`, и в `scripts/check.sh`, и в `Makefile`):
  - автоматически создаёт каталог `bin/` (`mkdir -p bin`);
  - поддерживает выбор профиля сборки через `DISPLAY_INSPECTOR_BUILD_PROFILE` или аргумент (`debug` по умолчанию для быстрого pre-commit с переиспользованием кэша `target/debug`, `release` для `make build`);
  - собирает единый бинарник `cargo build --bin display-inspector --all-features` (или с `--release`);
  - **атомарно перезаписывает** `bin/display-inspector` через временный файл `bin/.display-inspector.tmp.$$` + `chmod 0755` + `mv -f`, чтобы сбой или прерывание сборки никогда не оставляли битый бинарник, а при каждой новой сборке в `bin/display-inspector` всегда лежал строго самый свежий исполняемый файл;
  - выводит лаконичную отладочную сводку: профиль сборки, версию бинарника, путь `bin/display-inspector`, размер в байтах/КиБ, `SHA-256` (если доступен `sha256sum`) и время сборки.
- Обновить `Makefile`:
  - цель `build` собирает `--release` и публикует результат в `bin/display-inspector` через `scripts/build-latest.sh release`;
  - добавить удобные цели `build-dev` (`scripts/build-latest.sh debug`) и `run-latest` (запуск `bin/display-inspector`), а также `smoke` (`scripts/smoke-run.sh`).

### 2. Стадия запуска (Smoke Run) для скомпилированного бинарника (`scripts/smoke-run.sh`)
- Создать переиспользуемый скрипт `scripts/smoke-run.sh` (работает автономно в headless-среде, CI, SSH и локальном pre-commit без открытия GUI-окна и с защитой от зависаний через `timeout`, если он доступен):
  1. Проверяет, что `bin/display-inspector` существует, непустой и имеет бит исполнения (`-x`).
  2. Проверяет, что `bin/display-inspector` **не отслеживается git** (`git ls-files --error-unmatch bin/display-inspector` обязан вернуть ошибку) и покрыт `.gitignore` (`git check-ignore -q bin/display-inspector`).
  3. Запускает `bin/display-inspector --version` — код возврата `0`, вывод содержит `display-inspector`.
  4. Запускает `bin/display-inspector --help` — код возврата `0`, непустая справка.
  5. Запускает `bin/display-inspector --debug` — код возврата `0`, вывод содержит секцию отладочного журнала без паник.
  6. Негативный тест: запускает `bin/display-inspector --invalid-smoke-flag` — обязан вернуть ненулевой код (`2`) и напечатать структурированный `ErrorReport` в `stderr` без Rust panic/backtrace.
  7. Расширяемость (DRY): при наличии поддержки `--system-info` (задача `024`) автоматически прогоняет `bin/display-inspector --system-info --debug` и проверяет валидный вывод.
  8. Выводит наглядный итог по каждому шагу smoke-проверки и суммарное время выполнения.

### 3. Интеграция в `pre-commit`, `.githooks/pre-commit` и `scripts/check.sh`
- В `scripts/check.sh` (единая точка входа для `make check` и `.githooks/pre-commit`) встроить:
  - этап компиляции и обновления `bin/display-inspector` (`./scripts/build-latest.sh`);
  - этап smoke-запуска `bin/display-inspector` (`./scripts/smoke-run.sh`);
  - поддержку флага `--quality-only` (только `fmt`/`clippy`/`test`/гигиена/`shellcheck`), чтобы `.pre-commit-config.yaml` мог отображать **три наглядные независимые стадии** без дублирования логики:
    1. `display-inspector-quality` (`./scripts/check.sh --quality-only`);
    2. `display-inspector-compile` (`./scripts/build-latest.sh`);
    3. `display-inspector-smoke-run` (`./scripts/smoke-run.sh`).
- Проверить все новые скрипты через `shellcheck`.

## Тестирование и критерии приёмки
- [x] `bin/` добавлен в `.gitignore`; `git status` не показывает `bin/display-inspector` как untracked.
- [x] Повторный вызов `./scripts/build-latest.sh` атомарно перезаписывает `bin/display-inspector` самым свежим бинарником (проверено сменой профиля `release` → `debug` с новым SHA-256 и размером).
- [x] `./scripts/smoke-run.sh` проверяет наличие, права, gitignore-статус и 4+ реальных запуска `bin/display-inspector`.
- [x] `./scripts/check.sh` и `pre-commit run --all-files` проходят на 100% (включая `shellcheck` на новых скриптах).

## Итоги реализации и заметки
- **Каталог последнего бинарника (`bin/`):** добавлен в `.gitignore`; `scripts/build-latest.sh` собирает `display-inspector` (`debug` по умолчанию для быстрого pre-commit или `release` для `make build`), копирует во временный файл `bin/.display-inspector.tmp.$$` с `chmod 0755` и атомарно перезаписывает `bin/display-inspector` через `mv -f`, выводя версию, профиль, размер, `SHA-256` и длительность сборки.
- **Smoke-прогон (`scripts/smoke-run.sh`):** проверяет наличие/права `bin/display-inspector`, статус `git check-ignore` и отсутствие в индексе git, а затем с защитой `timeout` прогоняет `--version`, `--help`, `--debug`, негативный `--invalid-smoke-flag` (exit `2`, без паники) и автоматически подхватывает `--system-info --debug` после реализации задачи `024`.
- **Единый пайплайн без дублирования (DRY):** `scripts/check.sh` поддерживает `--quality-only` (6 шагов) и полный прогон по умолчанию (8 шагов, включая компиляцию и smoke-run), `.pre-commit-config.yaml` отображает 3 явных хука (`display-inspector-quality`, `display-inspector-compile`, `display-inspector-smoke-run`), `Makefile` дополнен целями `build`, `build-dev`, `smoke`, `run-latest`.
- **Проверенные команды (2026-12-26):** `./scripts/build-latest.sh release` (PASS), `./scripts/check.sh` (PASS, 8/8 шагов), `pre-commit run --all-files` (PASS, 3/3 хука), `git status -s` (`bin/` отсутствует в untracked).
