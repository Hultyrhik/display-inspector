# Задача 035: [GUI / Фундамент] Нормализация масштаба (текущие 150% → 100% по умолчанию), расчёт минимального размера окна и единый DRY-движок адаптивных таблиц

- **Приоритет:** Наивысший
- **Статус:** Finished
- **Зависимости:** `007`, `025`, `034`

## Цель
Заложить единый, чистый и математически предсказуемый фундамент вёрстки GUI (DRY / KISS), поверх которого реализуются исправления заголовка окна и всех вкладок (`036`, `037`, `038`, `039`):
1. Сделать **текущее отображение 150%** новым базовым масштабом **`100%` по умолчанию**, чтобы пользователь видел комфортный интерфейс без «ненормального» индикатора `150%`.
2. Вычислять **минимальный и стартовый размеры окна** программно из реальных минимальных ширин/высот таблиц и панелей, гарантируя, что окно невозможно уменьшить до состояния поломки GUI.
3. Создать **единый переиспользуемый движок адаптивных таблиц и карточных сеток** (`src/gui/table.rs`), который строго соблюдает ширину окна (`used_width <= available_width`), гарантирует выравнивание заголовков и строк с учётом скроллбара и принудительно переносит длинный текст внутри ячейки без выхода за правую границу.

## Контекст и результаты предварительного аудита кода
- **`src/gui/fonts.rs`:** сейчас `DEFAULT_ZOOM_FACTOR = 1.5`, `MIN_ZOOM_FACTOR = 0.75`, `MAX_ZOOM_FACTOR = 2.50`, `ZOOM_STEP = 0.125`.
- **`src/gui/mod.rs`:** `ctx.set_zoom_factor(vm.zoom_factor)` применяет `1.5`, а окно открывается с жёстко зашитыми `.with_inner_size([1180.0, 760.0])` и `.with_min_inner_size([780.0, 480.0])` в логических пикселях ОС. При масштабе `1.5x` это даёт всего `786 × 506 pt` при старте и `520 × 320 pt` на минимуме — этого недостаточно для таблиц и панелей.
- **`src/gui/views.rs` (строки 112–191):** в `draw_top_tab_bar` кнопка сброса выводит `150%` с подсказкой `"Reset zoom to 150% (Ctrl+0)"`, а также обнаружен баг порядка виджетов: `ComboBox("top_display_switcher")` оказался вставлен **между** кнопками `150%` и `-` внутри `Layout::right_to_left`, из-за чего контролы зума разорваны (`[-] [Display] [150%] [+]`).
- **`src/gui/views.rs` (таблицы):** использование `ui.add_sized([w, h], Label::new(...))` внутри `ui.horizontal(...)` и `Frame` внутри `horizontal_wrapped` с `.clamp(120.0, 210.0)` не ограничивает фактическую ширину колонок и не учитывает `item_spacing`, внутренние отступы `Frame` и ширину скроллбара.

## Требования

### 1. Нормализация масштаба: текущие `150%` → новые `100%` (DRY в `src/gui/fonts.rs`)
- Ввести разделение между базовым коэффициентом отрисовки и пользовательским зумом:
  - `pub const BASE_UI_SCALE: f32 = 1.5;` — базовый масштаб, сохраняющий 1-в-1 текущий визуальный размер шрифтов, отступов, иконок и виджетов (`150%` из задачи `034`);
  - `pub const DEFAULT_ZOOM_FACTOR: f32 = 1.0;` — пользовательский масштаб по умолчанию (**`100%`**);
  - `pub const MIN_ZOOM_FACTOR: f32 = 0.50;` (`50%`, эффективный `0.75`) и `pub const MAX_ZOOM_FACTOR: f32 = 2.00;` (`200%`, эффективный `3.00`);
  - `pub const ZOOM_STEP: f32 = 0.10;` (шаг `10%` даёт аккуратные целые значения `80%`, `90%`, `100%`, `110%`, `120%` без артефактов округления `112%`/`113%`);
  - чистая функция `pub fn effective_egui_zoom(user_zoom: f32) -> f32 { clamp_zoom(user_zoom) * BASE_UI_SCALE }` и `pub fn format_zoom_percent(user_zoom: f32) -> String`.
- В `src/gui/mod.rs`:
  - передавать в `ctx.set_zoom_factor(effective_egui_zoom(self.vm.zoom_factor))` при инициализации (`GuiApp::new`) и при изменении `vm.zoom_factor` в `update()`;
  - не дублировать умножение на `BASE_UI_SCALE` в других файлах.
- В `src/gui/views.rs` (`draw_top_tab_bar`):
  - сгруппировать кнопки масштаба подряд без разрывов (`[-]` `[100%]` `[+]`), вынеся `top_display_switcher` рядом отдельной группой;
  - обновить подпись и локализованный tooltip (`RU`: `"Сбросить масштаб к 100% (Ctrl+0)"`, `EN`: `"Reset zoom to 100% (Ctrl+0)"`).
- Согласование с задачей `019`: `[ui].ui_scale = 1.0` соответствует новому дефолтному `100%`.

### 2. Программный расчёт минимального и стартового размера окна (`src/gui/table.rs` / `src/gui/mod.rs`)
- Реализовать чистые функции `compute_min_window_size_pt() -> [f32; 2]`, `compute_min_window_size_px(effective_scale: f32) -> [f32; 2]` и `compute_default_window_size_px(effective_scale: f32) -> [f32; 2]`:
  - минимальная ширина в egui-поинтах рассчитывается как `max(TOP_BAR_MIN_WIDTH_PT, APP_LIST_MIN_TABLE_WIDTH_PT, APP_WATCH_MIN_WIDTH_PT, SYSTEM_DISPLAY_MIN_TABLE_WIDTH_PT) + PANEL_CHROME_PAD_X_PT` (единый источник правды — константы колонок!);
  - минимальная высота в egui-поинтах покрывает шапку вкладок, панель управления, заголовки и минимально читаемую рабочую область;
  - перевод в пиксели окна (`* BASE_UI_SCALE`) с разумным верхним пределом (чтобы окно гарантированно помещалось на типовых экранах `1280×720` / `1366×768` / `1920×1080`, например, не больше безопасного потолка при увеличении масштаба пользователем до `150%`–`200%`).
- Передавать рассчитанные значения в `ViewportBuilder::with_min_inner_size(...)` и `.with_inner_size(...)` в `launch_eframe` (`src/gui/mod.rs`).
- При изменении пользовательского зума (если требуется) обновлять минимальный размер через `ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(...))` с защитным потолком, чтобы высокий зум не «запирал» окно за пределами монитора.

### 3. Единый DRY-движок адаптивных таблиц и карточных сеток (`src/gui/table.rs`)
Создать модуль `src/gui/table.rs` (подключить в `src/gui/mod.rs`), без сторонних крейтов (KISS, ноль новых зависимостей в `Cargo.toml`):
- **Спецификация колонок (`ColumnSpec`):**
  - `id: &'static str`, `min_width: f32`, `max_width: Option<f32>`, `weight: f32` (`0.0` для фиксированных колонок типа `Inspect`/`Copy`/`PID`, `> 0.0` для гибких текстовых колонок), `align: ColumnAlign` (`Left` / `Right` / `Center`).
- **Математический решатель ширин (`solve_column_widths`):**
  - Принимает `available_width: f32`, `specs: &[ColumnSpec]`, `style: TableLayoutParams { col_gap, frame_h_margin, reserve_scrollbar }`.
  - Вычисляет `content_width = (available_width - frame_h_margin * 2.0 - scrollbar_w - col_gap * (n - 1)).max(0.0)`.
  - Сначала выделяет каждой колонке `min_width`, затем распределяет оставшуюся ширину пропорционально `weight` с учётом `max_width` (итеративно перераспределяя остаток от колонок, упёршихся в `max_width`).
  - Если `available_width` экстремально мал (например, в принудительно сжатом контейнере), пропорционально сжимает гибкие колонки (сохраняя фиксированные action-колонки до последнего), гарантируя **строгий инвариант**:
    `sum(widths) + col_gap * (n - 1) + frame_h_margin * 2.0 + scrollbar_w <= available_width + 0.5`.
- **Контейнер ячеек со строгим переносом строк (Zero Overflow):**
  - Хелперы `draw_table_header(...)` и `draw_table_row(...)` (а также вариант для фиксированной высоты строк в `ScrollArea::show_rows`).
  - Каждая ячейка рендерится строго в ограниченной области шириной `col_w` (`ui.allocate_ui_with_layout` + `ui.set_min_width(col_w)` + `ui.set_max_width(col_w)` или `UiBuilder::new().max_rect(...)`) с `TextWrapMode::Wrap` (`Label::new(...).wrap()`).
  - Длинные строки без пробелов (пути `/run/user/1000/...`, флаги `--arg=...`, `cmdline`) гарантированно переносятся внутри ширины ячейки и **никогда** не раздвигают соседние столбцы и не вылезают за правый край окна.
  - Внешний `Frame` строки и заголовка принудительно растягивается на `available_width` (`ui.set_min_width(...)`, `ui.set_max_width(...)`), исключая «полуширинные» таблицы.
  - Встроенная поддержка чередования фона строк (zebra striping), подсветки активной/выделенной строки и константы `SCROLLBAR_RESERVE_PT` для пиксельно точного совпадения шапки (вне `ScrollArea`) и тела таблицы (внутри `ScrollArea`).
- **Решатель адаптивной карточной сетки (`solve_card_grid`):**
  - Чистая функция `solve_card_grid(available_width, item_count, min_card_w, max_card_w, gap, connector_w) -> CardGridLayout { cols_per_row, card_width }`, гарантирующая `cols_per_row * card_width + gaps + connectors <= available_width` для карточек пайплайна вывода и GPU (переиспользуется в `039`).
- **Решатель двухсторонней шапки без наложений (`plan_split_bar_layout` + `draw_split_bar`) и проверка пересечений (`rects_overlap`):**
  - Чистая функция `plan_split_bar_layout(available_width, left_w, right_w, gap) -> SplitBarMode` (`SingleRow` с гарантированным зазором `left.right() + gap <= right.left()`, либо `TwoRows` при нехватке ширины) + хелпер `draw_split_bar(...)`, переиспользуемый в `036` (верхняя панель, заголовки категорий и `Debug & Diagnostics`), чтобы полностью исключить `Layout::right_to_left` внутри `horizontal_wrapped`.
  - Чистая геометрическая функция `pub fn rects_overlap(a: egui::Rect, b: egui::Rect, epsilon: f32) -> bool` для рантайм-диагностики и headless-тестов на отсутствие наложений (`036`–`039`).

### 4. Отладочная телеметрия вёрстки (Debug Info)
- Добавить компактную структуру `LayoutDiagnostics` в `GuiViewModel` (обновляемую каждый кадр без аллокаций):
  - `window_inner_px: [f32; 2]`, `central_avail_pt: [f32; 2]`, `min_inner_px: [f32; 2]`, `user_zoom_pct: u32`, `effective_egui_zoom: f32`, `pixels_per_point: f32`, `last_table_label: &'static str`, `last_table_used_pt: f32`, `last_table_avail_pt: f32`, `overlap_count: usize`, `chrome_mode: &'static str`.
- Отображать одну компактную моноширинную строку с этими метриками в заголовке `draw_debug_drawer` (`src/gui/views.rs`), чтобы мгновенно диагностировать любые расхождения масштаба/DPI/ширины на Xorg, Wayland, HiDPI и VM.

## Тестирование и критерии приёмки
- [x] Юнит-тесты в `src/gui/fonts.rs` и `src/gui/viewmodel.rs`:
  - `DEFAULT_ZOOM_FACTOR == 1.0`, `effective_egui_zoom(1.0) == 1.5`, отображение `"100%"`, `zoom_reset()` возвращает `1.0` (`100%`), шаги `step_zoom` и границы `MIN_ZOOM_FACTOR..=MAX_ZOOM_FACTOR`, защита от `NaN`/`Infinity`.
- [x] Юнит-тесты в `src/gui/table.rs`:
  - `solve_column_widths` на широких, средних, минимальных и экстремально узких окнах (`320`, `720`, `980`, `1400`, `2560 pt`) строго соблюдает `used_width <= available_width`, заполняет 100% доступной ширины при наличии гибких колонок и не отдаёт отрицательных/`NaN` ширин;
  - `solve_card_grid` строго соблюдает `row_width <= available_width` для `1..=8` карточек;
  - `plan_split_bar_layout` возвращает `SingleRow` при наличии зазора и `TwoRows` при нехватке места (ноль перекрытий), а `rects_overlap` корректно различает пересекающиеся и смежные прямоугольники;
  - `compute_min_window_size_px` / `compute_default_window_size_px` возвращают валидные размеры (`min <= default`, `min` покрывает сумму минимальных колонок всех таблиц).
- [x] В `draw_top_tab_bar` кнопки `[-]` `[100%]` `[+]` идут подряд, `top_display_switcher` не разрывает группу масштабирования.
- [x] В `Debug` drawer видна строка `LayoutDiagnostics` с текущим масштабом, размерами окна и геометрией таблицы.
- [x] Все проверки `./scripts/check.sh` проходят без предупреждений и ошибок.

## Результаты реализации и верификации
- **`src/gui/fonts.rs`:** добавлены `BASE_UI_SCALE = 1.5`, `DEFAULT_ZOOM_FACTOR = 1.0`, `MIN_ZOOM_FACTOR = 0.50`, `MAX_ZOOM_FACTOR = 2.00`, `ZOOM_STEP = 0.10` (с округлением до `1%`), `effective_egui_zoom()` и `format_zoom_percent()`.
- **`src/gui/table.rs`:** реализован единый pure-Rust движок вёрстки (константы минимальных ширин, `compute_min_window_size_pt/px`, `compute_default_window_size_px`, `ColumnSpec`/`TableLayoutParams`/`RowStyle`, `solve_column_widths`, `draw_table_header`, `draw_table_row`, `draw_table_row_fixed_height`, `solve_card_grid`, `plan_split_bar_layout`, `draw_split_bar`, `rects_overlap`).
- **`src/gui/viewmodel.rs`:** добавлена структура `LayoutDiagnostics` (обновляется каждый кадр без аллокаций) и обновлён юнит-тест `default_zoom_is_100_and_reset_restores_default`.
- **`src/gui/mod.rs`:** подключён `mod table`, везде используется `effective_egui_zoom`, размеры окна считаются программно (`with_inner_size`/`with_min_inner_size`), при смене зума отправляется `ViewportCommand::MinInnerSize` с защитным потолком.
- **`src/gui/views.rs`:** группа `[-] [100%] [+]` сгруппирована подряд без разрыва (подсказка RU/EN для `100%`), `top_display_switcher` вынесен рядом; в `draw_debug_drawer` выводится компактная строка `LayoutDiagnostics`.
- **Проверки:** `./scripts/check.sh` — **10/10 PASS** (`fmt`, `clippy --all-features`, `clippy --no-default-features`, 54/54 unit-теста + 24/24 no-default-features + 4/4 e2e, hygiene, desktop/appstream, `shellcheck`, сборка `bin/display-inspector`, smoke-run + matrix).
