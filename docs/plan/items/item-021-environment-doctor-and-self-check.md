# Задача 021: [Самодиагностика / UX] Встроенная команда `display-inspector doctor` для мгновенной проверки ОС, прав, сокетов и рендера

- **Приоритет:** Высокий
- **Статус:** Finished
- **Зависимости:** `004`, `006`, `007`, `011`, `016`, `020`, `024`

## Цель
Сделать первичную настройку и диагностику проблем на целевых машинах пользователей и администраторов мгновенной: добавить команду **`display-inspector doctor`** (и соответствующую секцию в GUI Debug Drawer / вкладке «Система и дисплей»), которая за < 1 секунду без побочных эффектов проверяет всю цепочку окружения (ОС, `glibc`, PARSEC/`hidepid`, ЗПС, сокеты X11/Wayland, куки `XAUTHORITY`, расширения сервера, `/proc` `fdinfo` и готовность библиотек GUI) и выдаёт готовый чек-лист `[OK]` / `[WARN]` / `[FAIL]` с командами исправления.

## Требования
1. **Единый движок самодиагностики в `core` (`run_environment_doctor` — 100% DRY):**
   - Переиспользует `SystemDisplayProfile` из `024` и специализированные пробы из `004`, `007`, `011`, `016`, `020` без дублирования чтения ОС/сокетов/DRM/шрифтов, выполняя 6 групп неинтрузивных проверок:
     1. **Платформа и ABI:** дистрибутив (`/etc/os-release`), версия ядра, архитектура CPU (`x86_64`, `aarch64`, `e2k`), версия `glibc`.
     2. **Контекст безопасности и изоляции:** текущий `UID`/пользователь, работа внутри SSH (`SSH_CONNECTION`), контейнера / Snap / Flatpak, параметры монтирования `/proc` (`hidepid=1/2`), а на **Astra Linux** — статус подсистемы **PARSEC** (текущий мандатный уровень/целостность, если доступно для чтения) и подсказка по **ЗПС (`astra-digsig-control`)**.
     3. **Обнаружение дисплеев и авторизации:** найденные сокеты `/tmp/.X11-unix/*`, абстрактные X11-сокеты и `/run/user/$UID/wayland-*`, статус резолвера `XAUTHORITY` (какой файл найден, читаем ли он, есть ли запись для целевого дисплея — без показа самих куки!).
     4. **Возможности оконного сервера:** пробный опрос доступного дисплея — тип сервера (`Xorg`, `XWayland`, `Xvnc`, `Xrdp`), версии `XRes` (`v1.2` полная точность байтов vs `v1.0` деградация), доступность `RECORD`, `RandR`, `MIT-SHM`, `XFixes`, загрузка слотов `MaxClients` и задержка round-trip в мс.
     5. **Доступность GPU / DRM / Wayland метрик:** проверка чтения `/proc/self/fdinfo` и наличия полей `drm-memory-*` / `anon_inode:dmabuf` на текущем ядре и видеодрайвере.
     6. **Готовность графического режима (`--gui` pre-flight без открытия окна):** проверка `dlopen`-доступности системных библиотек (`libX11` / `libwayland-client`, `libxkbcommon`, `libEGL` / `libGL` или software fallback) и наличия кириллических шрифтов.
     7. **Опциональные debug-утилиты сравнения (строго `[INFO]`, никогда не `[WARN]`/`[FAIL]`):** краткая строка о наличии `xrestop`/`x11-utils`/`xrandr`/`lsof`/`drm_info`/`wayland-info` с подсказкой `make install-debug-alternatives` и `make compare-alternatives` (переиспользование реестра из задачи `030`).
2. **CLI и GUI представление:**
   - `display-inspector doctor` — наглядный цветной (с поддержкой `NO_COLOR`/`--ascii`) чек-лист с итоговым резюме (`Environment Ready`, `Ready with Warnings (degraded features)`, `Action Required`) и точными шагами исправления для каждого `[WARN]` / `[FAIL]`.
   - `display-inspector doctor --format json` — структурированный JSON-вывод для автотестов упаковки `.deb` и корпоративных скриптов техподдержки, а также автоматическое включение вывода `doctor` в `--export-bundle` (задача `017`).
   - В GUI: вкладка **«System Doctor»** внутри панели `Debug Info` (и/или секция во вкладке «Система и дисплей») с кнопкой повторной проверки и копирования результата в буфер обмена — с переиспользованием движка адаптивных таблиц `035` и реестра пояснений `039` (DRY).

## Критерии приёмки
- [x] Юнит-тесты `run_environment_doctor` проверяют формирование статусов `[OK]`, `[WARN]` (например, только `XRes` v1.0 или отсутствие `drm-memory-*` на старом ядре Astra 1.7) и `[FAIL]` (0 дисплеев или неверный `XAUTHORITY`) с корректными рекомендациями на RU и EN.
- [x] Команда `display-inspector doctor` гарантированно не открывает GUI-окно, не будит спящий `XWayland on-demand` без необходимости и завершается за < 1 с (фактически ~55 мс).
- [x] Валидный JSON-вывод `display-inspector doctor --format json` проверен тестом и `python3 -m json.tool` (`JSON_PARSE_RC=0`).
- [x] Все проверки `./scripts/check.sh` проходят без ошибок (10/10 PASS).

## Итоги реализации
- Создан `crates/core/src/doctor.rs` (`run_environment_doctor`, `build_doctor_report`, `format_doctor_text`, `format_doctor_json`, 7 групп проверок поверх `SystemDisplayProfile`, `display_discovery`, `X11Backend`, `gpu_wayland` и реестра `scripts/debug-alternatives.sh` строго с `[INFO]`).
- Добавлен CLI-маршрут `display-inspector doctor` (`src/cli/doctor.rs`, `src/cli/args.rs`, `src/cli/mod.rs`) с поддержкой `--format text|json`, `--no-probe`, `--ascii` и `NO_COLOR`.
- В `--export-bundle` (`crates/core/src/bundle.rs`) автоматически добавляются `doctor-report.txt` и `doctor-report.json` (с `probe_server: false`, неинтрузивно).
- Во вкладку **«Система и дисплей»** GUI добавлена карточка **System Doctor** (`src/gui/views.rs`, `src/gui/viewmodel.rs`) поверх адаптивного табличного движка `src/gui/table.rs` с кнопками `Run Doctor` / `Re-run Doctor` и `Copy Report`.
- Проверено: `cargo test -p display-inspector-core doctor` (4/4 PASS), `./scripts/check.sh` (10/10 PASS, включая headless-тест отсутствия переполнений `headless_system_display_wayland_xwayland_no_overflow`), smoke-запуск `./bin/display-inspector doctor --no-probe --ascii` (55 мс) и валидация JSON (`JSON_PARSE_RC=0`).
