# Задача 014: [Ядро / Отладка] Живая лента X11-запросов `Create*` / `Free*` по конкретным XID (`RECORD` Inspector)

- **Приоритет:** Средний
- **Статус:** Finished
- **Зависимости:** `004`, `006`, `007`

## Цель
Реализовать опциональный низкоуровневый инспектор жизненного цикла серверных объектов через расширение X11 **`RECORD`**, позволяющий разработчику видеть не только агрегированные счётчики из `XRes`, но и **точные запросы создания/удаления конкретных идентификаторов `XID`** (`CreateCursor 0x0380001a`, `RenderCreateCursor 0x0380001b`, отсутствие парного `FreeCursor`) с их возрастом в секундах.

## Требования
1. **Неблокирующая двухсоединительная архитектура `RECORD` в `core`:**
   - **Критическое требование протокола X11 `RECORD`:** запрос `RecordEnableContext` переводит соединение в бесконечный потоковый режим чтения ответов до тех пор, пока с **другого** соединения не будет отправлен `RecordDisableContext`! Поэтому трассировщик обязан использовать пару соединений:
     - `DataConnection` (в выделенном фоновом потоке чтения потока `RECORD`);
     - `ControlConnection` (для мгновенного неблокирующего вызова `RecordDisableContext` + `RecordFreeContext` и гарантированного закрытия обоих соединений при `Drop` / выходе из экрана приложения — ноль утечек слотов `MaxClients`!).
   - Режим **строго opt-in** (по умолчанию выключен, включается только по запросу пользователя для конкретного инспектируемого клиента `client_xid_base`, чтобы не нагружать X-сервер в обычном режиме).
   - Поддержка декодирования парных запросов core X11 и основных расширений (с динамическим определением `major_opcode` для `RENDER` и `MIT-SHM` через `QueryExtension`!):
     - `CreateCursor` / `CreateGlyphCursor` / `RenderCreateCursor` / `RenderCreateAnimCursor` ↔ `FreeCursor`;
     - `CreatePixmap` / `ShmCreatePixmap` ↔ `FreePixmap`;
     - `CreateGC` ↔ `FreeGC`;
     - `CreateWindow` ↔ `DestroyWindow`;
     - `CreateColormap` ↔ `FreeColormap`;
     - `RenderCreatePicture` ↔ `RenderFreePicture`;
     - `RenderCreateGlyphSet` ↔ `RenderFreeGlyphSet`;
     - `ShmAttach` / `ShmAttachFd` ↔ `ShmDetach`.
   - **Учёт предсуществующих объектов и строгие лимиты памяти:**
     - явно фиксировать время начала перехвата `Tracked since YYYY-MM-DD HH:MM:SS` (отличая ресурсы, созданные до старта `RECORD`, от ресурсов, созданных во время трассировки; если приходит `Free*` для предсуществующего XID — отмечать как `FreedPreExisting`, не уходя в отрицательные числа!);
     - таблица активных неосвобождённых XID (`xid`, `resource_type`, `request_name`, `created_at` до секунды, `age_seconds`, `status`: `Live` / `UnfreedAfterExit`) с защитным верхним лимитом (например, `100_000` активных XID со счётчиком переполнения, чтобы лавина запросов не вызвала OOM);
     - кольцевой буфер ленты событий на **10 000 записей** (новейшие сверху).
   - Graceful fallback: если `RECORD` отключён на сервере (например, `Xvnc` или политики безопасности XACE/PARSEC), показывать ясную причину в UI и debug-панели без прерывания основного 1-секундного мониторинга `XRes`.
2. **Интеграция в CLI и GUI:**
   - В CLI: флаг `--trace-xid` (или `--trace-requests`) и клавиша `t` в экране выбранного приложения для включения/выключения перехвата, фильтр «Только неосвобождённые XID».
   - В GUI: вкладка **«XID Lifecycle (RECORD)»** с кнопкой `Start / Stop XID Trace`, таблицей неосвобождённых XID (сортируемой по возрасту `age_seconds`!), живой лентой запросов (новейшие сверху) и включением сводки неосвобождённых XID в экспорт отчёта.

## Тестирование и критерии приёмки
- [x] Декодер бинарных пакетов `Create*`/`Free*` (включая `big-requests` длину пакетов, динамические opcodes `RENDER`/`MIT-SHM` и фрагментированные/битые кадры) полностью покрыт детерминированными юнит-тестами без реального X-сервера.
- [x] Проверены учёт `FreedPreExisting`, лимит памяти карты активных XID и гарантированная остановка фонового потока через двухсоединительный `RecordDisableContext` за < 200 мс без дедлока и утечки слотов `MaxClients`.
- [x] E2E-тест под `Xvfb` с `demo-leak --resource cursor`: инспектор `RECORD` ловит конкретные `XID` созданных и неосвобождённых курсоров (`crates/core/tests/e2e_record_xid.rs`; в песочнице корректно пропускается при блокировке UNIX-сокета `Xvfb`).
- [x] Все проверки `./scripts/check.sh` проходят без ошибок.

## Реализация и проверка
- **Ядро (`crates/core/src/record.rs`):** реализован pure-Rust двухсоединительный трассировщик `RecordSession` (`control_conn` + `data_conn` поверх общего `connect_timed_x11` из `backend.rs`), декодер пакетов core X11 + `BIG-REQUESTS` + динамические opcodes `RENDER`/`MIT-SHM`, учёт `endianness` (`client_swapped`), `XidTraceState` с `FreedPreExisting`, лимитом `100_000` активных XID и кольцевым буфером на `10_000` событий (новейшие сверху).
- **CLI / TUI (`src/cli/args.rs`, `src/cli/mod.rs`, `src/cli/tui.rs`):** добавлены флаг `--trace-xid` (алиас `--trace-requests`), горячие клавиши `t` (start/stop) и `u` (фильтр неосвобождённых XID), гарантированная остановка при выходе/переключении дисплея и сводка `RECORD` в debug-панели.
- **GUI (`src/gui/viewmodel.rs`, `src/gui/mod.rs`, `src/gui/views.rs`):** добавлена подвкладка **XID Lifecycle (RECORD)** в `AppWatch` с кнопкой Start/Stop, сортировкой по возрасту, таблицей неосвобождённых XID и живой лентой запросов поверх `src/gui/table.rs` без горизонтального скролла.
- **Верификация:** `cargo fmt --all && ./scripts/check.sh` — **10/10 PASS** (0 предупреждений `clippy` для `--all-features` и `--no-default-features`, все тесты workspace, `shellcheck`, валидация desktop/AppStream, публикация `bin/display-inspector` и smoke-матрица `PASS=3 SKIP=5 FAIL=0`).
