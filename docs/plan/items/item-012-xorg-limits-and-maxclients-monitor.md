# Задача 012: [Ядро / Здоровье сервера] Мониторинг лимитов Xorg (29-бит `MaxClients`, исчерпание пула XID клиента, ТОП-5 и прокси-утечки WM)

- **Приоритет:** Высокий
- **Статус:** Finished
- **Зависимости:** `004`, `006`, `007`

## Цель
Добавить глобальный мониторинг «здоровья» и ресурсных пределов оконного сервера Xorg/XWayland, заранее предупреждая разработчика и администратора как о глобальном исчерпании таблицы клиентов (`Maximum number of clients reached`), так и об исчерпании индивидуального пула XID отдельного приложения (`BadIDChoice`) или скрытом росте прокси-ресурсов оконного менеджера / композитора.

## Требования
1. **Математически точный расчёт лимитов X11 в `core` (без ошибки 32 vs 29 бит!):**
   - **Критическое правило протокола X11:** идентификаторы ресурсов XID имеют ширину **29 бит** (`0x1FFF_FFFF`, старшие 3 бита `29..=31` всегда равны `0`!).
   - Из `Setup` ответа X-сервера (`resource_id_mask` и `resource_id_base`):
     - размер пула XID на одного клиента: `max_xids_per_client = (resource_id_mask as u64) + 1` (при непрерывной младшей маске, с корректным подсчётом `1u64 << resource_id_mask.count_ones()` для произвольных масок);
     - общее число клиентских слотов в 29-битном пространстве: `total_client_slots = (1u64 << 29) / max_xids_per_client` (типичные значения Xorg `-maxclients`: `64`, `128`, `256`, `512`, `1024`, `2048`), где слот `0` зарезервирован самим X-сервером (`usable_client_slots = total_client_slots - 1`).
   - Расчёт метрик здоровья сервера (`ServerHealthSnapshot`):
     - заполнение таблицы клиентов: `active_clients / usable_client_slots` (`%`), отдельно — число собственных соединений `[self]` и число «осиротевших» слотов (`orphaned_clients`), впустую сжигающих лимит `MaxClients`;
     - **давление на индивидуальный пул XID каждого клиента:** `client.total_objects / max_xids_per_client * 100%` — раннее предупреждение, если одно «текущее» приложение накопило десятки/сотни тысяч объектов и рискует упасть с `BadIDChoice`;
     - суммарное число серверных объектов и суммарная память пиксмапов/ресурсов по всему серверу + **ТОП-5 клиентов-потребителей** по объектам и по памяти;
     - **индикатор прокси-роста WM / Композитора:** идентификация процесса оконного менеджера/композитора (`fly-wm`, `mutter`, `gnome-shell`, `kwin_x11`, `xfwm4`, `marco`, `picom`) и предупреждение, если при наблюдении за целевым приложением ресурсы `Pixmap`/`Picture` аномально растут на стороне самого композитора!
   - Уровни здоровья: `Healthy` (< 70% слотов и нет сирот), `Warning` (70–89% слотов или аномальный XID-пул клиента), `Critical` (>= 90% слотов или наличие `OrphanedLeak`).
2. **Отображение в CLI и GUI:**
   - В шапке CLI и GUI: компактный цветовой индикатор `Clients: 42 / 255 (16.5%) [self: 1, orphans: 2] | Objects: 12 450 | Server Mem: 318 MiB`.
   - В GUI: наглядная панель/карточка **«Server Health & Limits»** с прогресс-баром `MaxClients`, списком ТОП-5 потребителей и индикатором заполнения пула XID выбранного приложения.
   - В debug-панели и текстовом экспорте: сырые `resource_id_base`, `resource_id_mask`, `max_xids_per_client`, `total_client_slots`, `usable_client_slots`.
3. **Документация:**
   - Описать диагностику лимитов `MaxClients`, настройку `-maxclients` в Xorg и прокси-ресурсы композитора в `README.md`.

## Критерии приёмки
- [x] Юнит-тесты формулы 29-битного пространства XID проверяют все стандартные маски Xorg: `0x007fffff` (64 слота / 63 клиента), `0x003fffff` (128), `0x001fffff` (256), `0x000fffff` (512), `0x0007ffff` (1024), `0x0003ffff` (2048), а также защиту от деления на ноль при некорректной маске.
- [x] Проверены пороги `Healthy` / `Warning` / `Critical`, расчёт ТОП-5 и процента исчерпания клиентского XID-пула.
- [x] Значения `resource_id_base`, `resource_id_mask`, суммарных объектов и байтов сверены с `xdpyinfo` и `xrestop` через `make compare-alternatives` (задачи `030`–`032`, DRY; `./scripts/compare-alternatives.sh --self-test` PASS 9/9).
- [x] Индикаторы здоровья отображаются в CLI, GUI и отчёте экспорта.
- [x] Все проверки `./scripts/check.sh` проходят без ошибок.

## Заметки о реализации
- Добавлен pure-Rust модуль `crates/core/src/server_health.rs` (`XidSpaceInfo`, `ServerHealthLevel`, `ServerHealthSnapshot`, `TopConsumerEntry`, `WmProxyCounts`, `WmProxyWarning`, `compute_server_health`, `extract_wm_proxy_counts`, `is_window_manager_name`, `client_xid_pool_pct`, `format_number_spaced`).
- `SessionController` отслеживает `last_wm_proxy_counts` и автоматически пересчитывает `last_server_health` при каждом `refresh_list_manual()`.
- `export.rs` включает сырую строку `XID Space` (`resource_id_base`, `resource_id_mask`, `max_xids_per_client`, `total_client_slots`, `usable_client_slots`) в заголовок `.txt`-отчётов.
- TUI (`src/cli/tui.rs`) отображает компактную цветовую строку здоровья сервера в шапке `AppList` и сырые поля XID-пространства в debug-панели `AppList`/`AppWatch`.
- GUI (`src/gui/worker.rs`, `src/gui/views.rs`) отображает карточку **Server Health & Limits (29-bit XID)** с прогресс-баром `MaxClients`, причинами предупреждений, кликабельными ТОП-5 потребителями по объектам и памяти (без горизонтального скролла), индикатор `XID Pool` в `AppWatch` и сырые параметры в debug-панели.
- `README.md` дополнен таблицей стандартных масок Xorg `-maxclients`, описанием уровней здоровья и прокси-ресурсов композитора/WM.
- Верификация: `./scripts/check.sh` (10/10 PASS, включая `fmt`, `clippy --all-features` и `--no-default-features`, все тесты, `shellcheck`, `build-latest`, `smoke-run`, `local-matrix`) и `./scripts/compare-alternatives.sh --self-test` (PASS 9/9).
