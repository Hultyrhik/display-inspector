# Задача 036: [GUI / Окно и шапка] Кастомная панель заголовка (кнопка закрытия «×» + hover-подсказки), устранение перекрытия элементов шапки и автотесты на отсутствие наложений

- **Приоритет:** Наивысший
- **Статус:** Finished
- **Зависимости:** `035`

## Цель
Сделать верхнюю часть окна GUI безупречной по UX, визуальной аккуратности и математической защищённости от наложений на всех оконных менеджерах (Wayland/GNOME/Mutter, KDE, Sway, Xorg, Astra Fly, RDP/VNC):
1. **Полностью устранить перекрытие элементов шапки** (например, вкладки `System & Display (...)` и кнопки `Light`), исправить **все аналогичные места** в коде GUI и покрыть их автоматическими headless-тестами на отсутствие пересечений прямоугольников виджетов.
2. **Заменить примитивные «квадратные» кнопки Wayland CSD на полноценную кастомную строку заголовка окна (`egui`):** с традиционной чёткой кнопкой закрытия **`×`**, иконками сворачивания (`—`) и разворачивания/восстановления (`□`/`❐`) и **подробными локализованными hover-подсказками** на всех кнопках управления окном и верхней панели.

## Контекст и выявленные причины проблем
По результатам детального аудита `src/gui/` и `Cargo.lock`:
1. **Причина перекрытия `System & Display` и кнопки `Light` (и ещё 2 аналогичных бага в `src/gui/views.rs`):**
   - В [views.rs](../../../src/gui/views.rs) используется антипаттерн `ui.with_layout(Layout::right_to_left(Align::Center), ...)` **внутри** `ui.horizontal_wrapped(...)` в трёх местах:
     1. `draw_top_tab_bar` (строка `104`): левая группа (`Applications (N)` + `System & Display (Wayland + XWayland · 1)` ≈ `415 pt`) + правая группа (`Debug` + `+` + `150%` + `ComboBox(170 pt)` + `-` + `Light` ≈ `435 pt`) = `850 pt`, тогда как стартовая ширина окна `1180 / 1.5 = 786 pt`. В `egui` `Layout::right_to_left` начинает раскладку от правого края влево и **не останавливается у конца левой группы**, из-за чего крайняя левая кнопка правого блока (`Light`) буквально рисуется поверх вкладки `System & Display`!
     2. `draw_system_display_view` (строка `1519`, заголовки 5 категорий): `right_to_left` для бейджа `Источники: N` внутри `horizontal_wrapped` наезжает на название/бейдж категории при узком окне.
     3. `draw_system_debug_diagnostics` (строка `2464`, заголовок `Debug & Diagnostics`): `right_to_left` для кнопки `Debug Info` наезжает на заголовок секции.
   - Дополнительно в `draw_top_tab_bar` селектор `top_display_switcher` с жёсткой шириной `170.0 pt` был вставлен между `150%` и `-`, разрывая группу масштабирования.
2. **Причина «квадрата» вместо `×` и отсутствия hover-подсказок на кнопках управления окном:**
   - В `Cargo.toml` крейт `eframe` подключён с `default-features = false, features = ["glow", "x11", "wayland", "default_fonts"]` (без `sctk-adwaita`). На Wayland-композиторах без server-side decorations (GNOME/Mutter) `winit` использует минималистичный `FallbackFrame` из `smithay-client-toolkit`, который рисует кнопки управления окном в виде голых цветных **квадратов** без символа `×` и без каких-либо всплывающих подсказок при наведении.
   - Включать `sctk-adwaita` не оптимально: он всё равно не даёт hover-подсказок и рискует нарушить инвариант ADR-001 (лишние системные библиотеки/зависимости). Интегрированная кастомная строка заголовка `egui` (`.with_decorations(false)`) даёт 0 новых крейтов, 0 жёстких ELF `DT_NEEDED`, единый Dark/Light стиль, чёткий векторный крестик `×` и полноценные локализованные `on_hover_text(...)` везде!

## Требования

### 1. Полное устранение перекрытий в шапке и во всех split-строках GUI (DRY / KISS)
- Заменить **все 3 вхождения** `Layout::right_to_left` внутри `horizontal_wrapped` в `src/gui/views.rs` (`draw_top_tab_bar`, заголовки категорий в `draw_system_display_view`, заголовок в `draw_system_debug_diagnostics`) на единый безопасный хелпер **`draw_split_bar(...)`** из `src/gui/table.rs` (`035`):
  - вычисляет режим через `plan_split_bar_layout(available_width, left_w, right_w, gap)`:
    - `SingleRow` — когда `left_w + gap + right_w <= available_width` (левая и правая области строго изолированы по `Rect`, `left.right() + gap <= right.left()`);
    - `TwoRows` — автоматический перенос правой группы на вторую аккуратную строку, когда обе группы не помещаются в одну (например, при длинных русских заголовках, `Wayland + XWayland`, высоком зуме `150%`–`200%` или минимальном размере окна).
- Оптимизировать компактность `draw_top_tab_bar`:
  - сгруппировать элементы логично и без разрывов: слева — вкладки (`Applications`, `System & Display`); справа — `[Polling…]` `[Theme]` `[Display selector]` `[-]` `[100%]` `[+]` `[Debug Info]`;
  - сделать ширину `ComboBox("top_display_switcher")` адаптивной (компактной `110..150 pt` вместо раздутых `170.0 pt`), чтобы на стандартном окне вся шапка уверенно умещалась в **1 строку** без переноса и без наложений;
  - добавить локализованные `on_hover_text(...)` **на каждую кнопку/контрол** верхней панели (`Applications (Ctrl+1)`, `System & Display (Ctrl+2)`, переключатель темы Light/Dark, селектор дисплеев с текущим `DISPLAY`, кнопки `-` / `100%` / `+`, `Debug Info`).
- Ввести жёсткое правило: **ноль `Layout::right_to_left` внутри `horizontal` / `horizontal_wrapped`** во всём `src/gui/` (зафиксировать статическим тестом!).

### 2. Кастомная панель заголовка окна (`src/gui/chrome.rs`) с традиционной кнопкой «×» и hover-подсказками
Создать чистый UI-модуль `src/gui/chrome.rs` (подключить в `src/gui/mod.rs`, 0 `unsafe`, 0 новых крейтов):
- **Режим декораций окна:**
  - В `launch_eframe` (`src/gui/mod.rs`) включать `.with_decorations(false)` по умолчанию (когда переменная окружения `DISPLAY_INSPECTOR_NATIVE_DECORATIONS` не установлена в `1`/`true`, оставляя удобный escape-hatch для пользователей тайловых WM типа i3/Sway).
  - Учесть высоту кастомного заголовка (`TITLE_BAR_HEIGHT_PT`, например `30.0 pt`) в `compute_min_window_size_pt()` из `035`.
- **Верхняя панель заголовка (`TopBottomPanel::top("window_title_bar")`):**
  - Слева: компактный бейдж/название `display-inspector v<ver>` + краткий контекст активного дисплея/режима (например, `:0 [XWayland]`).
  - Центральная/свободная зона:
    - перетаскивание окна мышью (`ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag)` при зажатии ЛКМ / `drag_started_by(PointerButton::Primary)`);
    - двойной клик ЛКМ по свободной области заголовка → `Maximized(!is_maximized)`.
  - Справа — **3 традиционные кнопки управления окном** (с векторной отрисовкой через `egui::Painter` для идеальной чёткости на любом масштабе `50%..200%` и 0 проблем со шрифтами, с плавной hover-подсветкой и локализованными `on_hover_text` на `RU` / `EN`):
    1. **Свернуть (`—`):** чёткая горизонтальная линия; действие `ViewportCommand::Minimized(true)`; tooltip: `RU: "Свернуть окно"` / `EN: "Minimize window"`.
    2. **Развернуть / Восстановить (`□` / `❐`):** одна рамка для обычного окна или двойная перекрытая рамка, когда `is_maximized == true` (`ctx.input(|i| i.viewport().maximized.unwrap_or(false))`); действие `ViewportCommand::Maximized(!is_maximized)`; tooltip: `RU: "Развернуть окно (или двойной клик по заголовку)"` / `"Восстановить размер окна"`, `EN: "Maximize window (or double-click title bar)"` / `"Restore window size"`.
    3. **Закрыть (`×`):** **традиционный чёткий крестик `×`** (две диагональные скруглённые линии `Painter::line_segment`, **НЕ квадрат!**), при наведении фон кнопки окрашивается в семантический красный (`pal.orphaned`) с контрастным белым крестиком; действие `ViewportCommand::Close`; tooltip: `RU: "Закрыть окно (Alt+F4)"` / `EN: "Close window (Alt+F4)"`.
- **Полноценное изменение размера окна за края и углы (8 направлений):**
  - Чистая unit-тестируемая функция `pub fn hit_test_resize_direction(window_rect: Rect, pos: Pos2, border_px: f32) -> Option<egui::ResizeDirection>`, покрывающая все 4 стороны (`North`, `South`, `East`, `West`) и 4 угла (`NorthWest`, `NorthEast`, `SouthWest`, `SouthEast`) с комфортной зоной захвата (`~6.0 pt`, без перехвата кликов по кнопкам внутри).
  - Соответствующая смена курсора (`CursorIcon::ResizeHorizontal` / `ResizeVertical` / `ResizeNwSe` / `ResizeNeSw`) и вызов `ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir))` при нажатии ЛКМ (отключается, когда окно максимизировано).
- **Внешняя рамка окна:** аккуратный 1-пиксельный контур (`pal.border`) по периметру окна, чтобы окно визуально отделялось от фоновых окон в тёмной и светлой темах.

### 3. Автоматические headless-тесты `egui` на отсутствие перекрытий и переполнений + Debug Info
- Создать переиспользуемый тестовый модуль/хелпер в `src/gui/` (`#[cfg(test)]`), использующий **чистый headless `egui::Context::run(egui::RawInput { screen_rect, .. }, ...)`** (работает напрямую в `cargo test` без `Xvfb`, без X11/Wayland и без OpenGL!):
  - Хелпер `assert_rects_non_overlapping_and_contained(screen_rect: Rect, items: &[(&str, Rect)])`:
    - проверяет **каждую пару** виджетов на отсутствие пересечения (`!rects_overlap(a, b)` с допуском `0.5 pt` на общие границы) и в случае падения печатает точные имена обоих перекрывшихся виджетов и их координаты `Rect`;
    - проверяет, что каждый виджет лежит строго внутри `[screen_rect.left(), screen_rect.right() + 0.5]`.
  - Матрица прогона для `draw_window_title_bar` и `draw_top_tab_bar`:
    - ширины в egui-поинтах: минимальная ширина из `compute_min_window_size_pt()`, `720.0`, `786.0` (точный сценарий бага `1180 / 1.5`), `1024.0`, `1440.0`;
    - языки: `Language::En` и `Language::Ru` с длинным бейджем `Wayland + XWayland · 2`;
    - состояния: `worker_busy = true/false`, `maximized = true/false`.
  - Проверки порядка элементов:
    - `-` строго левее `100%`, `100%` строго левее `+`;
    - `Minimize` строго левее `Maximize/Restore`, `Maximize/Restore` строго левее `Close (×)`.
- **Статическая проверка отсутствия опасного паттерна:** юнит-тест, сканирующий `src/gui/*.rs` (или гарантированный через код-ревью + тест) на отсутствие `Layout::right_to_left` внутри `horizontal_wrapped` / `horizontal`.
- **Debug Info (`LayoutDiagnostics`):**
  - Обновлять `vm.layout_diagnostics.overlap_count` и `vm.layout_diagnostics.chrome_mode` (`"custom"` / `"native"`) каждый кадр для шапки/заголовка;
  - Отображать `chrome=custom | header_mode=1-row/2-row | overlaps=0` в `draw_debug_drawer` (с подсветкой предупреждением, если `overlaps > 0`).

## Тестирование и критерии приёмки
- [x] Headless `egui::Context::run` тесты подтверждают: **0 перекрытий** между всеми элементами `window_title_bar` и `top_tab_bar` (включая `System & Display` и `Light`) на всех тестовых ширинах (`min_width`, `720`, `786`, `1024`, `1440 pt`) для `RU` и `EN` и с длинным бейджем `Wayland + XWayland`.
- [x] Юнит-тесты `hit_test_resize_direction` проверяют все 8 зон (4 ребра + 4 угла) и отсутствие срабатывания внутри рабочей области окна.
- [x] Кнопка закрытия окна рисуется традиционным чётким крестиком **`×`** (красная подсветка при наведении), а все 3 кнопки окна (`Minimize`, `Maximize/Restore`, `Close`) и все элементы верхней панели имеют локализованные `RU`/`EN` hover-подсказки.
- [x] В `src/gui/` полностью устранены все вхождения `Layout::right_to_left` внутри `horizontal_wrapped` (подтверждено тестом / аудитом).
- [x] `verify-binary-abi` / проверка ELF подтверждает `0` новых жёстких GUI `DT_NEEDED` зависимостей.
- [x] Все проверки `./scripts/check.sh` проходят без предупреждений и ошибок.

## Результаты выполнения
- Создан `src/gui/chrome.rs` (0 `unsafe`, 0 новых крейтов): кастомная строка заголовка `TITLE_BAR_HEIGHT_PT = 30.0`, векторные кнопки `—`, `□`/`❐` и `×` (красный hover), локализованные `RU`/`EN` hover-подсказки, перетаскивание (`StartDrag`), двойной клик maximize/restore, 1 px рамка, 8-сторонний resize (`hit_test_resize_direction`, `RESIZE_BORDER_PT = 6.0`) и escape-hatch `DISPLAY_INSPECTOR_NATIVE_DECORATIONS=1|true`.
- Переписан `draw_split_bar` в `src/gui/table.rs` на строгое разбиение на непересекающиеся `Rect` (`left_rect` / `right_rect`) без `Layout::right_to_left`; в `compute_min_window_size_pt()` учтена высота `TITLE_BAR_HEIGHT_PT`.
- В `src/gui/views.rs` заменены все 3 вхождения `Layout::right_to_left` в `horizontal_wrapped` (`draw_top_tab_bar`, заголовки категорий `draw_system_display_view`, `draw_system_debug_diagnostics`) на `draw_split_bar`; оптимизирована верхняя панель (`ComboBox` 124 pt, порядок `[Polling…] [Theme] [Display] [-] [100%] [+] [Debug Info]`, локализованные `on_hover_text`), добавлена подсветка предупреждением при `overlap_count > 0` в `draw_debug_drawer`.
- В `src/gui/viewmodel.rs` и `src/gui/mod.rs` добавлены `header_mode` (`1-row`/`2-row`), `chrome_mode` (`custom`/`native`) и живой подсчёт `overlap_count` из `TitleBarMetrics` и `TopBarMetrics`.
- Добавлены headless `egui::Context::run` тесты (`title_bar_headless_has_no_overlap_and_proper_button_order`, `top_tab_bar_headless_has_zero_overlaps_and_proper_order`), юнит-тесты `hit_test_resize_direction` / `parse_native_decorations_flag` и статический тест `gui_sources_have_no_right_to_left_layout_calls`.
- Проверка `./scripts/check.sh`: **10/10 PASS** (59 unit-тестов бинарника, 4 E2E `Xvfb`, hygiene/shellcheck/desktop/appstream, build + smoke-run).
- Проверка `readelf -d bin/display-inspector | grep NEEDED`: только `libgcc_s.so.1`, `libm.so.6`, `libc.so.6`, `ld-linux-x86-64.so.2` (0 новых жёстких GUI-зависимостей).
