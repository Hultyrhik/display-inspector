# Задача 013: [Ядро / UX] Режим «Снимок До / После» (Baseline & Diff) с фильтрацией шума

- **Приоритет:** Высокий
- **Статус:** Finished
- **Зависимости:** `004`, `005`, `006`, `007`

> **Связь с задачей `033`:** `033` реализует **межтиковое** скрытие и удаление неизменившихся снимков (`tick[i]` vs `tick[i-1]`) внутри `HistoryBuffer`. Данная задача (`013`) реализует сравнение с зафиксированным базовым снимком (`Current` vs `Baseline`). При реализации `013` переиспользовать общий паттерн фильтров и перепривязки выделенной строки по `sequence_no` (DRY).

## Цель
Реализовать интуитивный режим сравнения **«До / После» (Baseline & Diff)** внутри `SessionController` для хирургически точного поиска утечек при воспроизведении тестового сценария (например: «зафиксировал Baseline → 10 раз открыл и закрыл контекстное меню / окно → мгновенно увидел чистый невозвратный прирост `+10 Cursor`, `+2 Pixmap` без постороннего фонового шума»).

## Требования
1. **Единая логика Baseline & Diff в `core` (`SessionController` — DRY):**
   - Поддержка `BaselineSnapshot` (с точным таймстампом фиксации `YYYY-MM-DD HH:MM:SS`) в обоих режимах:
     - **для списка всех клиентов (`ListDiff`):** появившиеся новые клиенты (`+NEW`), завершившиеся чисто клиенты (`EXITED`), новые осиротевшие клиенты (`+ORPHAN`), а для продолжающих работать клиентов — чистая дельта `Δ objects` и `Δ bytes` (сопоставление по паре `(client_id, ProcessIdentity)` для защиты от совпадения PID!);
     - **для выбранного приложения (`AppDiff`):** по каждому типу серверных объектов (`Cursor`, `Pixmap`, `Window`, `GC`, `Picture`, `ShmSeg` и др.) — `Baseline`, `Peak since Baseline`, `Current`, `Net Δ (Current - Baseline)`, `% Δ` и флаг `UnreclaimedGrowth` (`Current > Baseline`).
   - Возможность как держать Baseline в оперативной памяти сессии, так и сохранить/загрузить эталонный снимок с диска (`--save-baseline <PATH>` / `--diff-baseline <PATH>`), обеспечивая задел для автоматического регрессионного контроля в `018`.
   - Автоматическое включение подробной секции `Baseline vs Current Comparison` в текстовый экспорт `.txt` (из `005`), если Baseline активен.
2. **UX в CLI / TUI:**
   - Клавиша `b` — зафиксировать/перезаписать Baseline (в шапке появляется индикатор `Baseline: YYYY-MM-DD HH:MM:SS (elapsed: MM:SS)`), `B` — сбросить Baseline, `f` — фильтр «показать только изменившиеся относительно Baseline (`Net Δ != 0`)».
   - Наглядные колонки `Base` и `Δ vs Base` с цветовой подсветкой положительного прироста.
   - Поддержка в неинтерактивном CLI: `display-inspector -a myapp --once --save-baseline before.bin` (или `.json`) → воспроизведение сценария → `display-inspector -a myapp --once --diff-baseline before.bin`.
3. **UX в GUI:**
   - Кнопки **«Set Baseline (До)»**, **«Clear Baseline»** и переключатель **«Changed Only (`Δ != 0`)»** на панели инструментов списка и инспектора приложения; дополнительные колонки `Base` / `Δ vs Base` строятся поверх единого DRY-движка адаптивных таблиц (`035`/`037`/`038`) без горизонтального переполнения.
   - На интерактивном графике времени (из `007`) — чёткая вертикальная пунктирная линия в момент установки Baseline и горизонтальная пунктирная линия базового уровня объектов.

## Критерии приёмки
- [x] Юнит-тесты `ListDiff` и `AppDiff` покрывают появление новых типов ресурсов, полное освобождение до нуля, нулевую дельту, пик выше базы с возвратом к норме (`Peak > Base, Current == Base`) и невозвратную утечку `Cursor` + появление `OrphanedLeak`.
- [x] Работает идентично в TUI, неинтерактивном CLI (`--save-baseline` / `--diff-baseline`) и GUI с точными таймстампами до секунды.
- [x] Экспорт `.txt` корректно рендерит блок сравнения с Baseline.
- [x] Все проверки `./scripts/check.sh` проходят без ошибок.

## Результат реализации и проверки
- **Ядро (`crates/core/src/baseline.rs`):** реализованы `BaselineSnapshot` (`schema_version = 1`), `ListDiff` (с защитой от PID-reuse по `(client_id, ProcessIdentity)`), `AppDiff` (`Base`/`Peak`/`Current`/`Net Δ`/`% Δ`/`unreclaimed_growth`), отслеживание пиков и zero-dependency JSON сохранение/загрузка (`save_to_file`/`load_from_file`).
- **Интеграция в `SessionController` и `export.rs`:** добавлены `capture_baseline`, `set_baseline`, `clear_baseline`, `toggle_baseline_changed_only`, `current_list_diff`, `current_app_diff` и автоматическая секция `--- Baseline vs Current Comparison ---` в `.txt`-отчёте.
- **CLI / TUI (`src/cli/{args,mod,tui}.rs`):** флаги `--save-baseline <PATH>` и `--diff-baseline <PATH>` для режимов списка и приложения, горячие клавиши `b` / `B` / `f`, индикатор `Baseline: YYYY-MM-DD HH:MM:SS (elapsed: MM:SS)` и колонки `Base` / `Δ vs Base` с цветовой подсветкой роста.
- **GUI (`src/gui/{viewmodel,views,plot}.rs`):** кнопки `Set Baseline (До)` / `Clear Baseline` и фильтр `Changed Only (Δ != 0)` в `AppList` и `AppWatch`, компактная таблица `AppDiff` поверх `src/gui/table.rs` без горизонтального переполнения, вертикальная и горизонтальная пунктирные линии базового уровня на графике `plot.rs`.
- **Верификация:** `./scripts/check.sh` — **10/10 PASS** (fmt, clippy `--all-features` и `--no-default-features`, unit/headless/e2e тесты, hygiene/YAML/links, desktop/AppStream, shellcheck, сборка `bin/display-inspector`, smoke-run).
