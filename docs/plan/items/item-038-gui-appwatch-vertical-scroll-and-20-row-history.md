# Задача 038: [GUI / Инспектор приложения] Вертикальный скролл экрана AppWatch, гарантированные 20 видимых строк истории с плейсхолдерами и прокрутка истории

- **Приоритет:** Наивысший
- **Статус:** Finished
- **Зависимости:** `035`, `036`

## Цель
Гарантировать, что при нажатии **`Inspect`** на приложении пользователь **всегда** может комфортно просматривать и всю аналитику, и таблицу **Истории (`History`)** — без обрезания даже на небольших экранах и при открытых панелях отладки:
1. Добавить **внешнюю вертикальную прокрутку** на экране `AppWatch` (при сохранении закреплённой верхней навигации).
2. Обеспечить в блоке **Истории** гарантированную видимую высоту **не менее 20 строк одновременно** с аккуратными **плейсхолдерами**, когда накоплено меньше 20 записей.
3. Сохранить и отполировать **собственный вертикальный скролл внутри таблицы истории** (с виртуализацией до 10 000 записей и закреплённой шапкой колонок).

## Контекст и выявленная причина проблемы (`src/gui/views.rs`)
По результатам аудита `draw_app_watch_view` (строки 668–1370):
- Вся страница `AppWatch` рендерится напрямую в `CentralPanel` **без внешнего `ScrollArea::vertical()`**.
- Суммарная высота блоков над строками истории составляет `~657 pt` (без баннера утечки и debug-панели): верхняя панель (`44 pt`) + панель управления `AppWatch` (`40 pt`) + подвкладки (`32 pt`) + KPI-чипы (`55 pt`) + `Resource Breakdown` (`~200 pt`) + график (`220 pt` в `src/gui/plot.rs`) + панель истории и шапка (`66 pt`).
- При масштабе `1.5x` (новые `100%`) высота окна `760 px` даёт всего `506 pt` (остаток под историю: **`-151 pt` — полностью скрыта!**), а даже на развёрнутом окне `1080p` (`~680 pt`) под строки истории остаётся `~23 pt` (`0–1` строка, или `0` строк при баннере утечки / открытом `Process & Debug`).

## Требования

### 1. Закреплённая шапка навигации + внешний вертикальный скролл `AppWatch`
- Оставить **закреплёнными (sticky)** сверху в `draw_app_watch_view`:
  - строку управления (`← Back to List`, имя приложения, `Client ID`, бейдж `● LIVE 1s` / `⏸ PAUSED` / `● DISCONNECTED` + кнопка паузы/возобновления, счётчик `Records: N / 10000`, кнопка `Save History .txt (Ctrl+S)`, кнопка `Return to Live` при закреплённой строке);
  - строку подвкладок (`Обзор и ресурсы` / `Визуальный обзор`) и разделитель.
- Добавить в закреплённую шапку удобную кнопку быстрого перехода **`↓ История / ↓ History`** (плавно прокручивает внешний скролл прямо к блоку истории, чтобы к 20 строкам можно было прыгнуть в 1 клик).
- Обернуть **всю рабочую область** подвкладки `Обзор и ресурсы` (баннеры `ORPHANED POST-EXIT LEAK` / `SUSPECTED LEAK`, заметку `disconnect_note`, KPI-карточки, `Resource Breakdown`, график `draw_multi_series_plot`, панель инструментов истории, диалог подтверждения удаления неизменившихся снимков, `Process & Debug` drawer и саму таблицу истории) во внешний **`ScrollArea::vertical().id_salt("app_watch_page_scroll").auto_shrink([false, false])`**.
- Убедиться, что внешний скролл не создаёт горизонтального переполнения (`max_width <= available_width - SCROLLBAR_RESERVE_PT`).

### 2. Гарантированные 20 видимых строк истории с плейсхолдерами и внутренний скролл
- Ввести единую константу (DRY) в `src/gui/viewmodel.rs` (или `src/gui/table.rs`):
  - `pub const MIN_VISIBLE_HISTORY_ROWS: usize = 20;`
  - чистые функции `history_display_row_count(visible_len: usize) -> usize` (`visible_len.max(MIN_VISIBLE_HISTORY_ROWS)`), `history_placeholder_count(visible_len: usize) -> usize` (`MIN_VISIBLE_HISTORY_ROWS.saturating_sub(visible_len)`) и `history_viewport_height(row_height: f32) -> f32`.
- Оформить блок **Истории** в аккуратную карточку (`Frame`) с:
  1. **Панелью инструментов истории:** счётчики (`показано V / всего T`, `скрыто H`, `удалено D`), кнопки `Hide unchanged` / `Delete unchanged` (из `033`), кнопка `Process & Debug`, индикатор числа заполненных слотов (`N / 20` до заполнения первых 20 строк) и кнопка **`↑ К последнему (#N)` / `↑ Jump to Latest`** для мгновенного возврата в верх внутреннего скролла.
  2. **Закреплённой шапкой колонок (вне внутреннего `ScrollArea`):**
     - перевести таблицу истории на единый движок `src/gui/table.rs` (`035`), удалив старое ветвление `compact_hist = avail_w < 760.0` и фиксированные `add_sized`;
     - колонки на **100% ширины карточки** (с точным учётом `SCROLLBAR_RESERVE_PT`): `#`, `Timestamp`, `Status`, `Objects`, `Δ Obj`, `Memory`, `Events` (гибкая, с переносом/tooltip);
     - заголовки и ячейки выровнены пиксель-в-пиксель.
  3. **Внутренней областью прокрутки строк истории (`ScrollArea::vertical().id_salt("history_10k_scroll")`):**
     - задать **фиксированную минимальную и рабочую высоту вьюпорта** ровно на `MIN_VISIBLE_HISTORY_ROWS` (20 строк) — `.min_scrolled_height(viewport_h).max_height(viewport_h)` + `.auto_shrink([false, false])`, чтобы таблица истории **всегда отображала минимум 20 строк одновременно** и не сжималась в полоску;
     - использовать `show_rows(ui, row_height, total_display_rows, |ui, range| ...)` — сохраняя **O(1) виртуализацию на 10 000 записей** без просадок FPS!
  4. **Поведение плейсхолдеров (`vis_idx >= visible_len`):**
     - реальные записи рендерятся сверху (`0..visible_len`, newest first: индекс `0` всегда свежайший тик) и кликабельны для закрепления (`pin_history_index` / `return_to_live`);
     - пустые слоты `visible_len..20` рендерятся как аккуратные некликабельные строки-плейсхолдеры (приглушённая зебра, номер слота `·`, моноширинные прочерки `—`, а на первом пустом слоте — локализованная подсказка в колонке `Events`: например, `"Ожидание следующего тика (1с)…"` / `"Waiting for next 1s sample…"` при активном `LIVE`, `"Мониторинг на паузе"` / `"Watch paused"` на паузе или `"Скрыто фильтром без изменений"` / `"Filtered by unchanged toggle"` при активном `hide_unchanged`);
     - благодаря плейсхолдерам таблица **не дёргается по высоте** каждую секунду во время первых 20 секунд наблюдения и сразу наглядно показывает 20-строчное окно истории;
     - клик по строке-плейсхолдеру безопасно игнорируется (не меняет `selected_history_index`).

### 3. Миграция таблицы `Resource Breakdown` и аудит графика в `AppWatch`
- Перевести таблицу `Resource Breakdown` (`breakdown_scroll` в `draw_app_watch_view`) на единый движок `src/gui/table.rs` (`035`):
  - выровненная шапка (`Plot`, `Resource`, `Count`, `Bytes`, `Δ 1s`, `Δ Sess`, `% Obj`) вне `ScrollArea::vertical`, тело внутри `breakdown_scroll` с `SCROLLBAR_RESERVE_PT` и строгим переносом длинных имён ресурсов;
  - ширина таблицы строго `100%` доступной ширины карточки, ноль горизонтального переполнения.
- Проверить `draw_multi_series_plot` (`src/gui/plot.rs`):
  - ширина графика всегда строго равна `ui.available_width()` (без переполнения вложенного `ScrollArea`);
  - убедиться, что клик по точке графика корректно закрепляет запись истории, а подсказка `Plot` читаема при новом масштабе `100%` (`1.5x`).

### 4. Отладочная информация (Debug Info)
- В `draw_process_debug_drawer` добавить строку телеметрии истории и вьюпорта:
  - `History viewport: {MIN_VISIBLE_HISTORY_ROWS} visible rows (real={visible_len}, placeholders={placeholder_count}, retained={total_len}/{max}, inner_h={viewport_h:.0} pt)`.
- Обновлять `vm.layout_diagnostics` геометрией таблиц `Resource Breakdown` и `History`.

## Тестирование и критерии приёмки
- [x] Юнит-тесты в `src/gui/viewmodel.rs` / `src/gui/table.rs`:
  - `history_display_row_count(0) == 20`, `(1) == 20`, `(19) == 20`, `(20) == 20`, `(21) == 21`, `(10_000) == 10_000`;
  - `history_placeholder_count(0) == 20`, `(5) == 15`, `(20) == 0`, `(500) == 0`;
  - ширины колонок `HISTORY_COLUMNS` и `BREAKDOWN_COLUMNS` строго укладываются в `available_width` без переполнения;
  - защита выбора: попытка закрепить индекс вне `0..visible_len` (например, индекс плейсхолдера) не меняет `selected_history_index`.
- [x] Headless `egui::Context::run` тест (на базе харнесса из `036`) проверяет `draw_app_watch_view` при `0`, `3`, `20` и `200` записях истории: ноль перекрытий элементов шапки/таблиц и гарантированная видимость блока истории.
- [x] При нажатии `Inspect` страница `AppWatch` прокручивается вертикально, шапка управления остаётся доступной, а таблица истории всегда целиком видима и никогда не обрезается.
- [x] При малом числе записей (`1..19`) таблица истории сразу показывает 20 строк (реальные записи + плейсхолдеры), не прыгает по высоте и поддерживает плавную внутреннюю прокрутку при `> 20` записях (до `10 000`).
- [x] Все проверки `./scripts/check.sh` проходят без ошибок.

## Результаты реализации и верификации
- В `src/gui/table.rs` добавлены декларативные спецификации `HISTORY_COLUMNS`/`HISTORY_TABLE_PARAMS` (`history_min_table_width_pt() = 582 pt`) и `BREAKDOWN_COLUMNS`/`BREAKDOWN_TABLE_PARAMS` (`breakdown_min_table_width_pt() = 496 pt`) с юнит-тестом `history_and_breakdown_columns_fit_without_overflow`.
- В `src/gui/viewmodel.rs` добавлены `MIN_VISIBLE_HISTORY_ROWS = 20`, чистые хелперы `history_display_row_count`, `history_placeholder_count`, `history_viewport_height`, флаги `scroll_to_history_requested` / `history_scroll_to_top_requested` и юнит-тест `history_viewport_helpers_and_placeholder_bounds`.
- В `src/gui/plot.rs` минимальная ширина графика смягчена с `240.0` до `160.0` для предотвращения переполнения внутри вложенных скролл-областей.
- В `src/gui/views.rs` переработан `draw_app_watch_view`:
  - шапка управления и подвкладки остались закреплёнными, добавлена кнопка быстрого перехода `↓ История` / `↓ History`;
  - вся рабочая область `Overview & Resources` обёрнута во внешний `ScrollArea::vertical().id_salt("app_watch_page_scroll")`;
  - `Resource Breakdown` мигрирован на `table.rs` (шапка вне `breakdown_scroll`, перенос длинных имён ресурсов, 100% ширины);
  - `History` оформлена отдельной карточкой с тулбаром (счётчик слотов `N / 20`, кнопка `↑ К последнему (#N)` / `↑ Jump to Latest`, фильтры и `Process & Debug`), закреплённой шапкой `HISTORY_COLUMNS`, внутренним `ScrollArea::vertical().id_salt("history_10k_scroll")` фиксированной высотой ровно на `20` строк (`min_scrolled_height` + `max_height`), O(1) виртуализацией `show_rows` и некликабельными плейсхолдерами с локализованными подсказками;
  - в `draw_process_debug_drawer` добавлена строка телеметрии `History viewport: 20 visible rows (real=..., placeholders=..., retained=.../..., inner_h=... pt)`, обновляется `vm.layout_diag`;
  - добавлен headless `egui::Context::run` тест `app_watch_headless_renders_with_0_3_20_200_records_and_no_overflow`.
- Верификация: `cargo test --bin display-inspector gui::` — 40/40 PASS; `./scripts/check.sh` — 10/10 PASS (fmt, clippy с/без features, все тесты workspace, doc/links, desktop/appstream, shellcheck, сборка `bin/display-inspector`, smoke-тесты и локальная матрица окружений).
