# Задача 033: [Ядро / CLI / GUI] Скрытие и удаление неизменившихся снимков истории (Hide & Purge Unchanged Snapshots)

- **Приоритет:** Наивысший
- **Статус:** Finished
- **Зависимости:** `005`, `006`, `007`

## Цель
Добавить в **ядро (`display-inspector-core`)**, **CLI/TUI** и **GUI** единый, быстрый и безопасный механизм работы со снимками истории в режиме слежения (`AppWatch`, буфер до 10 000 записей), в которых **ничего не изменилось** по сравнению с предыдущим хронологическим снимком:
1. **Переключатель скрытия (неразрушающий фильтр):** одним нажатием клавиши / кнопки скрыть «тихие» снимки без изменений; повторным нажатием мгновенно вернуть отображение всех снимков без потери данных.
2. **Постоянное удаление (сжатие очереди):** отдельная кнопка / действие с подтверждением, чтобы **безвозвратно удалить** неизменившиеся промежуточные снимки, освободив слоты кольцевого буфера (10 000 записей) и оперативную память.

> **Отличие от задачи `013` (Baseline & Diff):** `033` фильтрует и сжимает **межтиковые** снимки (`tick[i]` vs `tick[i-1]`) внутри `HistoryBuffer`. Задача `013` сравнивает текущее состояние с зафиксированным базовым снимком (`Current` vs `Baseline`). Обе функции используют единый стиль фильтров и переиспользуют общие примитивы без дублирования.

## Требования

### 1. Единая логика в `core` (`HistoryBuffer` и `SessionController` — DRY / KISS)
Все проверки, индексы и удаление реализуются **один раз** в `crates/core/src/history.rs` и прокидываются в `SessionController` (`crates/core/src/session.rs`), чтобы CLI/TUI и GUI не дублировали логику:

- **Точный предикат `HistoryBuffer::is_record_unchanged(&self, index: usize) -> bool`:**
  Сравнивает запись `records[index]` с её предыдущей хронологической записью `records[index + 1]` (в хранилище порядок strictly **newest-first**: `0` = новейшая, `len - 1` = самая старая).
  Запись считается **изменившейся** (НЕ подлежит скрытию и НЕ подлежит удалению), если выполняется **любое** из условий:
  1. `index + 1 >= self.records.len()` — **опорная (anchor / самая старая) запись** не имеет предшественника и никогда не считается неизменившейся;
  2. `rec.events.is_some()` — на тике произошло любое событие (`LeakStatusChanged`, `ProcessStatusChanged`, `ProcessExited`, `OrphanedLeakDetected`, `InheritedSocketFdSuspected`, `ServerDisconnected`, `SkippedTicks`, `Note`);
  3. изменился статус процесса, вердикт утечки или символ `/proc/<pid>/stat` (`process_status`, `leak_status`, `proc_state_char`);
  4. изменились агрегаты (`total_objects`, `pixmap_bytes`, `total_estimated_bytes`);
  5. изменился состав ресурсов `rec.resources != prev.resources` — **обязательно**, чтобы ловить **обмены с нулевой нетто-дельтой** (например, `+1 Pixmap, -1 Cursor` при `delta_total_objects == 0`!);
  6. изменились метаданные `rec.meta` (быстрая проверка `Arc::ptr_eq`, при несовпадении — `PartialEq`, ловит смену заголовков окон, PID, сокетов и т. д.).
  - *Политика по `vm_rss_bytes`:* колебания `vm_rss_bytes` сами по себе (шум аллокатора при неизменных X11-объектах) **не** считаются изменением ресурсного снимка; это явно отражается в подсказке UI и в debug-строке фильтра.

- **Структура статистики `HistoryCompactionReport` (для UI и debug info):**
  - `unchanged_total: usize` — всего неизменившихся тиков (включая `latest`, если он тихий);
  - `purgeable_count: usize` — количество строго промежуточных тиков (`0 < index < len - 1`), которые безопасно удалить;
  - `deleted_count: usize` — фактически удалено (при вызове сжатия);
  - `remaining_records: usize` — осталось записей после сжатия;
  - `freed_slots: usize` — освобождено слотов в очереди (`max_records - remaining_records`);
  - `estimated_bytes_freed: usize` — оценка освобождённой памяти в байтах.

- **Методы `HistoryBuffer`:**
  - `unchanged_stats(&self) -> HistoryCompactionReport` (без мутаций, `O(N)`);
  - `visible_indices(&self, hide_unchanged: bool) -> Vec<usize>` — возвращает индексы в порядке newest-first; при `hide_unchanged == true` всегда оставляет опорную запись (`len - 1`), все изменившиеся записи и **новейшую запись (`0`)** (чтобы пользователь всегда видел живую метку последнего опроса и не думал, что мониторинг завис, с отдельной пометкой в UI, если она сама не изменилась);
  - `purge_unchanged(&mut self) -> HistoryCompactionReport` — в один проход (`O(N)`) **безвозвратно удаляет** только строго промежуточные неизменившиеся записи (`0 < index < len - 1` и `is_record_unchanged(index)`):
    - **инварианты сохранности:** `index == 0` (`latest()`) и `index == len - 1` (`oldest()` anchor) **никогда** не удаляются;
    - **инвариант дельт:** поскольку каждая удаляемая запись идентична своему предшественнику `prev`, все значения `delta_total_objects`, `delta_total_bytes`, `resource_deltas_at(...)` и `resource_summary()` остаются **математически неизменными**;
    - `next_sequence_no`, `total_recorded` и `dropped_count` не ломаются; добавляется отдельный счётчик `purged_unchanged_count: u64` (для отличия ручной очистки от вытеснения по переполнению кольца `dropped_count`);
    - после удаления вызывается `self.records.shrink_to_fit()` (или сжатие лишней ёмкости), чтобы реально освободить память;
    - операция **идемпотентна**: повторный вызов при отсутствии кандидатов возвращает `deleted_count: 0`.
  - Вспомогательный метод `find_index_by_sequence(&self, sequence_no: u64) -> Option<usize>` — сохраняет выбор/закрепление (pin) строки при включении фильтра или удалении снимков!

- **Обновление метаданных экспорта `.txt` (`crates/core/src/export.rs`):**
  - В строке `History Buffer :` заголовка отчёта выводить `purged_unchanged={}` рядом с `recorded={}, dropped={}` (для прозрачной отладки и воспроизводимости баг-репортов).
  - Экспорт по умолчанию сохраняет все оставшиеся в очереди записи (не теряет данные скрытно, даже если включён фильтр скрытия); если фильтр скрытия активен в момент экспорта, статус-сообщение UI явно уточняет это.

- **Методы `SessionController` (`crates/core/src/session.rs`):**
  - Обёртка `purge_unchanged_history(&mut self) -> HistoryCompactionReport` (плюс запись `tracing::info!` в `DebugLogBuffer` с `deleted_count`, `remaining`, `freed_slots`, `estimated_bytes_freed`).

### 2. UX и горячие клавиши в CLI / TUI (`src/cli/tui.rs`)
- Новое состояние в `TuiState`: `hide_unchanged: bool` (по умолчанию `false`) и диалог подтверждения в `TuiOverlay::ConfirmPurgeUnchanged { candidates: usize, freed_bytes: usize }` (защита от случайного удаления!).
- **Свободные мнемонические клавиши в `AppWatch` (без конфликтов с существующими `p`/`Space`/`r`/`F5`/`w`/`e`/`d`/`?`/`q`/`Esc`):**
  - `c` — **переключатель скрытия неизменившихся снимков** (`Changed only` ON/OFF); повторное нажатие возвращает все снимки.
    - При переключении выбор в таблице истории перепривязывается по `sequence_no`; если выбранная строка оказалась скрыта, выбор безопасно переходит на ближайшую видимую запись (или индекс `0` / Live).
  - `X` (`Shift+X`) — **открыть подтверждение удаления** неизменившихся снимков из очереди (если `purgeable_count == 0`, сразу показать в статусе `Queue already compact: 0 unchanged snapshots to delete`).
    - В оверлее подтверждения: точное число удаляемых записей, освобождаемых слотов (`free slots`) и байт (`~X KiB`), подсказка `Enter / y: Delete permanently   Esc / n: Cancel`.
- **Информативность заголовка, таблицы и footer:**
  - Заголовок таблицы истории:
    - обычно: `History (newest first: {total}/{max})` (если `purged > 0`, добавить ` | purged: {purged}`);
    - при активном фильтре: `History (changed: {visible}/{total}, hidden: {hidden}/{max})` + заметный индикатор `[FILTER: CHANGED ONLY]`!
  - Новейшая строка (`index == 0`), если она не изменилась, помечается аккуратным маркером `=` (или `[same]`), чтобы было видно: мониторинг жив, но изменений не было.
  - Обновить строку подсказок внизу (`footer`) и окно справки (`?` Help overlay), включая ASCII-фоллбек (`--ascii`).
  - В debug-панели (`d`) отображать краткую строку состояния очереди/фильтра: `history: retained=N/10000, unchanged=U, purgeable=P, purged=D, dropped=E, mem≈X KiB`.

### 3. UX и элементы управления в GUI (`src/gui/viewmodel.rs`, `src/gui/worker.rs`, `src/gui/views.rs`)
- **ViewModel (`GuiViewModel`):**
  - `pub hide_unchanged: bool` (по умолчанию `false`);
  - `pub confirm_purge_unchanged: bool` (показ компактного подтверждения удаления без блокировки 60 FPS UI);
  - перепривязка `selected_history_index` по `sequence_no` при переключении `hide_unchanged` и при событии `WorkerEvent::HistoryPurged { report, generation }`;
  - методы `toggle_hide_unchanged(&mut self, history: &HistoryBuffer)` и `remap_selection_after_purge(&mut self, history: &HistoryBuffer, prev_seq: Option<u64>)`.
- **Worker (`WorkerCommand` / `WorkerEvent`):**
  - `WorkerCommand::PurgeUnchangedHistory`;
  - `WorkerEvent::HistoryPurged { generation: u64, report: HistoryCompactionReport }`.
  - Вся мутация `HistoryBuffer` выполняется строго в фоновом воркере (через `SessionController::purge_unchanged_history`), затем инкрементируется `generation`, чтобы `PlotCache` корректно инвалидировался.
- **Панель инструментов над таблицей истории в `AppWatch` (`src/gui/views.rs`):**
  - **Кнопка-переключатель** (выделяется при активном состоянии, работает как toggle):
    - `RU`: «Скрыть без изменений» / при включении «Показать все (скрыто: N)»
    - `EN`: `Hide unchanged` / when active `Show all (hidden: N)`
    - Подсказка (`on_hover_text`): объясняет критерий неизменности (состав ресурсов, размеры, байты, статусы, события, метаданные; без шума `vm_rss_bytes`) и то, что опорный и новейший снимки сохраняются.
  - **Кнопка постоянного удаления** (неактивна, когда `purgeable_count == 0`):
    - `RU`: `Удалить без изменений (P)`
    - `EN`: `Delete unchanged (P)`
    - По клику открывает компактный inline-бар / модальное окно подтверждения с точным числом удаляемых записей, освобождаемых слотов и байт, кнопками **`Удалить навсегда`** / **`Отмена`** (используем аккуратную цветовую семантику danger/warning из `Palette`).
    - После удаления показывается toast-уведомление: например, `Удалено 842 неизменившихся снимка — свободно 9 158 / 10 000 слотов (~190 KiB)`.
  - **Индикатор очереди и отладки:**
    - В заголовке истории показывать `(показано V / всего T, скрыто H)` и бейдж `Удалено: D`, если `purged_unchanged_count > 0`;
    - В `Process & Debug` drawer добавить метрики `Unchanged`, `Purgeable`, `Purged total`, `Dropped (ring overflow)`, `History est. RAM`.
- **Локализация (`RU`/`EN`):** все новые подписи, тултипы, подтверждения и уведомления поддерживают оба языка (переиспользуя существующий `Language` из `vm.lang` / `controller.language()`).

## Тестирование и критерии приёмки
- [x] Юнит-тесты `HistoryBuffer` в `crates/core/src/history.rs`:
  - `is_record_unchanged`: опорная запись (`oldest`) всегда `false`; полностью идентичный тик `true`; тик с `vm_rss_bytes`-шумом при идентичных X11-ресурсах `true`; нетто-нулевой обмен (`+1 Pixmap, -1 Cursor`) `false`; изменение `pixmap_bytes`, `process_status`, `leak_status`, `meta` или наличие `TickEvent` → `false`.
  - `visible_indices(true)` / `visible_indices(false)`: всегда сохраняет `0` (`latest`) и `len - 1` (`anchor`), повторное переключение восстанавливает полный список.
  - `purge_unchanged`: удаляет только промежуточные неизменившиеся тики, **никогда** не трогает `latest` и `anchor`, сохраняет `delta_total_objects`, `delta_total_bytes`, `resource_deltas_at(...)` и `resource_summary()`, увеличивает `purged_unchanged_count`, освобождает слоты очереди и идемпотентна при повторном вызове.
- [x] Юнит-тесты `export.rs`: заголовок `.txt` включает `purged_unchanged=<N>`.
- [x] Юнит-тесты CLI TUI (`src/cli/tui.rs`): клавиша `c` включает/выключает скрытие (повторное нажатие возвращает все строки), сохраняет/корректно сдвигает выбор по `sequence_no`; клавиша `X` открывает подтверждение, `n`/`Esc` отменяет без потерь, `y`/`Enter` удаляет неизменившиеся снимки и обновляет статус-бар; Help overlay и footer содержат новые клавиши.
- [x] Юнит-тесты GUI ViewModel (`src/gui/viewmodel.rs`): переключение `hide_unchanged`, перепривязка `selected_history_index` по `sequence_no`, корректное обновление после `purge_unchanged` и пустой/неизменившийся сценарий (0 удаляемых).
- [x] Все проверки `./scripts/check.sh` проходят без ошибок.

## Результаты верификации
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `cargo clippy --all-targets --no-default-features -- -D warnings` — PASS.
- `./scripts/check.sh` (`[1/8]`..`[8/8]`) — PASS (`bin`: 36 passed, `e2e_xvfb_leaks`: 4 passed, `display-inspector-core`: 74 passed, `fixtures_e2e`: 2 passed, `visual_capture_e2e`: 1 passed, `xvfb_integration`: 1 passed / 1 ignored, local matrix: PASS=3 SKIP=5 FAIL=0).
