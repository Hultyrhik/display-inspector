# Задача 017: [Ядро / Экспорт] Версионированный JSON / CSV, Markdown-буфер и санитизированный «Пакет диагностики для баг-репорта»

- **Приоритет:** Высокий
- **Статус:** Finished
- **Зависимости:** `005`, `006`, `007`, `011`, `012`, `013`, `016`

## Цель
Расширить подсистему экспорта (поверх базового `.txt` из задачи `005`) строго версионированным **JSON**, защищённым от формульных инъекций **CSV**, копированием компактной **Markdown-сводки** для трекеров задач и генерацией полностью санитизированного **«Пакета диагностики для баг-репорта» (`.tar.gz`)** в один клик или одной командой.

## Требования
1. **Единый потоковый движок экспорта в `core` (DRY):**
   - Автовыбор формата по `--format <txt|json|csv|md>` или по расширению выходного файла `-o`:
     - **`.txt`** — подробный человекочитаемый отчёт (из `005`);
     - **`.json`** — машиночитаемый отчёт с обязательным полем **`"schema_version": "1.0"`** (гарантия обратной совместимости для внешних скриптов QA/CI при обновлениях `0.<N>`!), включающий метаданные сервера, `ServerHealthSnapshot` (`MaxClients`), `Baseline/Diff`, вердикт утечек, все до 10 000 записей истории (новейшие первыми), `GpuWaylandMetrics` и неосвобождённые XID из `RECORD` (если трассировка включалась);
     - **`.csv`** — табличный таймсериес по стандарту RFC-4180 (`timestamp,record_index,app_name,pid,client_id,protocol,status,total_objects,pixmap_bytes,estimated_bytes,cursor_count,pixmap_count,window_count,gc_count,picture_count,shmseg_count,dmabuf_fds,gpu_mem_bytes,delta_objects,leak_status`) + **защита от CSV Formula Injection** (безопасная нейтрализация значений текстовых полей вроде имени/заголовка окна, начинающихся с `=`, `+`, `-`, `@`, `\t`, `\r`, чтобы открытие отчёта в Excel / LibreOffice Calc было на 100% безопасным!);
     - **`.md` (Markdown Summary)** — компактная готовая сводка с таблицами объектов, графиком-спарклайном в ASCII/Unicode и вердиктом утечек для мгновенной вставки в GitHub Issue / GitLab / Jira / Яндекс Трекер.
2. **Санитизированный «Пакет диагностики для баг-репорта» (`--export-bundle <PATH.tar.gz>`):**
   - Формируется средствами pure-Rust (`tar` + `flate2` без вызова внешних shell-команд!) и содержит:
     - `summary.md` и `report.txt`;
     - `history.json` и `history.csv`;
     - `environment-diagnostics.txt` (`/etc/os-release`, `uname`, архитектура, тип сессии, статус расширений X11, лимиты `MaxClients`, кольцевой журнал `DebugLogBuffer`).
   - **Многоуровневая санитизация секретов и приватных данных (обязательно по умолчанию):**
     - полный запрет на включение содержимого `.Xauthority` и любых куки;
     - фильтрация переменных окружения строго по белому списку дисплейных переменных (`DISPLAY`, `WAYLAND_DISPLAY`, `XDG_SESSION_TYPE`, `XDG_CURRENT_DESKTOP`, `DESKTOP_SESSION`, `LANG`, `TERM`) — никакие произвольные переменные окружения с токенами/ключами (`*TOKEN*`, `*KEY*`, `*SECRET*`, `*PASS*`, `AWS_*`, `GITHUB_*`) никогда не попадают в архив!
     - маскировка секретов и URL с учётными данными (`scheme://user:pass@host`) в `cmdline` процессов, плюс опциональный флаг `--anonymize` (маскировка имени пользователя `/home/<user>` → `/home/<USER>` и имени хоста для корпоративных сред Astra Linux!).
3. **Интеграция в CLI и GUI:**
   - В CLI: `--format <txt|json|csv|md>`, `--export-bundle <PATH>`, `--anonymize`.
   - В GUI: выбор формата сохранения (`TXT` / `JSON` / `CSV` / `MD`), кнопка **«Export Bug-Report Bundle (.tar.gz)»** (с чекбоксом `Anonymize username/hostname`) и кнопка **«Copy Markdown Summary»** (с безопасным fallback, если системный буфер обмена недоступен).

## Критерии приёмки
- [x] Юнит-тесты round-trip десериализации JSON (`schema_version == "1.0"`), экранирования RFC-4180 и защиты от CSV-инъекций (`=CMD(...)` в имени окна), структуры `.tar.gz` бандла.
- [x] Строгие security-тесты санитизации: ни один тестовый токен/пароль/куки из env или `cmdline` и ни одно имя `/home/alice` при `--anonymize` не встречаются ни в одном файле внутри бандла!
- [x] Потоковый экспорт 10 000 записей во все форматы выполняется за < 1 с без пиковых всплесков памяти.
- [x] Все проверки `./scripts/check.sh` проходят без ошибок.

## Реализация и верификация
- **Zero-dependency pure-Rust экспортёры (`crates/core/src/export.rs`):**
  - `ExportFormat` (`Txt`/`Json`/`Csv`/`Md`) с автоопределением по расширению и общим атомарным `export_history_atomic` (`temp` + `flush` + `sync_all` + `rename`, прямой поток для `/dev/stdout`/`FIFO`).
  - JSON (`EXPORT_JSON_SCHEMA_VERSION = "1.0"`): метаданные сервера, `ServerHealthSnapshot`, `HistoryBuffer`, приложение (с санитизацией `cmdline`), `leak_verdict`, `gpu_wayland`, `record_trace`, `baseline_diff` и все записи истории newest-first.
  - CSV (RFC-4180): точная схема из 20 колонок + `neutralize_csv_formula` (экранирование ведущих `=`, `+`, `-`, `@`, `\t`, `\r` апострофом).
  - Markdown: `render_history_markdown` / `write_history_md` с Unicode-спарклайном (`▁▂▃▄▅▆▇█`), таблицей ресурсов, блоком `Baseline vs Current` и последними 10 снимками.
  - Санитизация: `DISPLAY_ENV_ALLOWLIST`, `filter_allowed_env`, `redact_url_credentials`, `anonymize_text` (`/home/<user>` → `/home/<USER>`, имя пользователя и хоста), `sanitize_cmdline_full`.
- **Pure-Rust `.tar.gz` диагностический бандл (`crates/core/src/bundle.rs`):**
  - POSIX `ustar` tar + RFC-1952 gzip на базе RFC-1951 stored DEFLATE и IEEE CRC-32 (0 внешних зависимостей, 0 `unsafe`, 0 shell-вызовов).
  - Включает `summary.md`, `report.txt`, `history.json`, `history.csv`, `environment-diagnostics.txt` с белым списком env и санитизированным `DebugLogBuffer`.
- **CLI (`src/cli/args.rs`, `src/cli/mod.rs`):** добавлены `--format <txt|json|csv|md>`, `--export-bundle <PATH>`, `--anonymize`.
- **GUI (`src/gui/{viewmodel,worker,views,mod}.rs`):** селектор формата (`TXT`/`JSON`/`CSV`/`MD`), чекбокс `Anonymize`/`Анонимизировать`, кнопка `Export Bug-Report Bundle (.tar.gz)` и кнопка `Copy Markdown Summary` (`ctx.copy_text` + toast).
- **Проверки:** `cargo test -p display-inspector-core --lib export` — `9/9 PASS` за `0.14s` (включая 10 000 записей во все 4 формата и проверку `.tar.gz` через `tar -tzf` / `tar -xzOf` без утечки секретов/PII); `./scripts/check.sh` — `10/10 PASS`.
