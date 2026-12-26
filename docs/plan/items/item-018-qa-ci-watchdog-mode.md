# Задача 018: [CLI / Автоматизация] QA/CI Watchdog-режим (`--watch-seconds`, `--until-exit`, `--fail-on-leak`, `--baseline-file`, пороги)

- **Приоритет:** Высокий
- **Статус:** Finished
- **Зависимости:** `004`, `005`, `006`, `010`, `013`, `017`

## Цель
Превратить `display-inspector` в готовый инструмент автоматического контроля качества (QA / CI регрессия утечек графических ресурсов): позволить запускать неинтерактивный Watchdog параллельно с автотестами тестируемого GUI-приложения, отфильтровывать стартовый прогрев (`warmup`), проверять пост-выход процесса на `OrphanedLeak`, сверять метрики с порогами или эталонным JSON-бейзлайном, гарантированно сохранять артефакты (включая JUnit XML для CI) и возвращать строгие коды завершения.

## Требования
1. **CLI-интерфейс QA/CI Watchdog:**
   - Режимы длительности наблюдения (с шагом опроса `1 с`):
     - `--watch-seconds <N>` — наблюдать за целевым приложением (`-a` / `--pid` / `--id`) ровно `N` секунд;
     - `--until-exit` — наблюдать до завершения целевого процесса (с опциональным защитным таймаутом `--max-wait-seconds <T>`, чтобы зависший в CI тест не висел вечно!) **плюс обязательная фаза пост-проверки** `--post-exit-grace-secs <S>` (по умолчанию `3` с) для гарантированной поимки `OrphanedLeak` после закрытия процесса!
     - `--wait-for-app-secs <W>` — опциональное ожидание появления приложения на X-сервере до `W` секунд (удобно в CI, когда Watchdog и тестируемое приложение стартуют параллельно!).
   - **Прогрев без ложных срабатываний (`--warmup-seconds <S>`):**
     - игнорировать легитимную первичную инициализацию шрифтов/окон/пиксмапов в первые `S` секунд старта приложения и автоматически фиксировать `Baseline` сразу после окончания прогрева!
   - **Гибкие правила прохождения гейта (`--fail-on-leak` и пороги):**
     - `--fail-on-leak` — вернуть код ошибки `10` при обнаружении `SuspectedLeak` или `OrphanedLeak`;
     - `--max-objects <N>` и `--max-object-growth <+N>` (относительно конца прогрева / Baseline);
     - `--max-memory-mb <MB>` и `--max-memory-growth-mb <+MB>`;
     - `--max-resource <TYPE>=<N>` и `--max-resource-growth <TYPE>=<+N>` (например, `--max-resource Cursor=50 --max-resource-growth Cursor=2`, поддерживается множественное указание без учёта регистра имени типа);
     - `--baseline-file <PATH.json>` — сравнение с эталонным отчётом предыдущего релиза.
   - **Отчётность для CI-систем:**
     - `-o <PATH>` (`txt` / `json` / `csv` / `md`) и `--export-bundle <PATH.tar.gz>` — гарантированное сохранение всей истории даже при падении по порогу или получении `SIGTERM` / `SIGINT`;
     - `--junit-xml <PATH>` — генерация компактного стандартного JUnit XML отчёта (чтобы GitHub Actions, GitLab CI и Jenkins нативно отображали вердикт проверки утечек по каждому порогу в UI пул-реквеста!);
     - `--quiet` — лаконичный однострочный/блочный итоговый вердикт `PASS` / `FAIL` в `stdout`.
2. **Единая документированная таблица кодов возврата (`Exit Codes`):**
   - `0` — `PASS`: утечек и превышений порогов не обнаружено;
   - `1` — системная ошибка / невозможно подключиться к оконному серверу / ошибка записи отчёта;
   - `2` — ошибка аргументов CLI, конфликт кандидатов `-a` или приложение не появилось за `--wait-for-app-secs`;
   - `10` — `FAIL`: обнаружена утечка (`SuspectedLeak` / `OrphanedLeak`) или нарушен заданный порог;
   - `124` — истёк защитный таймаут `--max-wait-seconds` в режиме `--until-exit`;
   - `130` — прервано пользователем/системой (`SIGINT` / `SIGTERM`, отчёт `-o` при этом сброшен на диск).
3. **Документация:**
   - Добавить готовый рецепт GitHub Actions / GitLab CI с `xvfb-run` и `display-inspector --until-exit --fail-on-leak` в `README.md`.

## Критерии приёмки
- [x] Юнит-тесты парсера порогов, логики `--warmup-seconds`, генератора `--junit-xml` и всех кодов возврата (`0`, `1`, `2`, `10`, `124`, `130`).
- [x] E2E-тест под `Xvfb` №1: `demo-leak --resource cursor --retain-after-exit` + Watchdog `--until-exit --fail-on-leak -o report.json --junit-xml junit.xml` → код выхода `10`, валидные `report.json` и `junit.xml`.
- [x] E2E-тест под `Xvfb` №2: `demo-leak --cleanup` + Watchdog `--until-exit --fail-on-leak` → код выхода `0`.
- [x] E2E-тест №3: `--wait-for-app-secs 5` корректно дожидается приложения, стартовавшего через 1 секунду после запуска Watchdog.
- [x] Все проверки `./scripts/check.sh` проходят без ошибок.

## Результаты реализации и верификации
- Реализовано UI-независимое ядро `crates/core/src/watchdog.rs` (`WatchdogExitCode`, `WatchdogDuration`, `ResourceThreshold`, `WatchdogPolicy`, `WatchdogBaseline`, `WatchdogObservation`, `WatchdogReport`, `evaluate_watchdog_policy`, атомарный `write_junit_xml` с XML-экранированием, `parse_plus_u64`/`parse_plus_f64`).
- Добавлены CLI-флаги Watchdog в `src/cli/args.rs` и раннер `src/cli/watchdog.rs` с ожиданием приложения (`--wait-for-app-secs`), прогревом (`--warmup-seconds`), пост-выходной проверкой (`--post-exit-grace-secs`), защитным таймаутом (`--max-wait-seconds`), обработкой `SIGINT`/`SIGTERM` (`130`) и гарантированным сохранением `-o`, `--export-bundle`, `--junit-xml`.
- Добавлены рецепты GitHub Actions и GitLab CI (`xvfb-run`) и таблица кодов завершения в `README.md`.
- Верификация:
  - `./scripts/check.sh` — **10/10 PASS** (fmt, clippy `--all-features`/`--no-default-features`, unit/integration tests, hygiene/links, desktop/appstream, shellcheck, build-latest, smoke-run).
  - `DISPLAY_INSPECTOR_REQUIRE_XVFB=1 cargo test --test e2e_watchdog -- --nocapture` — **3/3 PASS** под реальным `Xvfb`.
