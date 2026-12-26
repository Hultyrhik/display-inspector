# Задача 024: [Ядро / Система и Дисплей] Полный инспектор ОС, графического стека, пайплайна вывода на монитор и реестра источников (файлы/директории)

- **Приоритет:** Наивысший
- **Статус:** Finished
- **Зависимости:** `003`, `023`

## Цель
Реализовать в независимом от UI ядре `display-inspector-core` (`crates/core`, строго по ADR-001, DRY и KISS) исчерпывающий, безопасный (`unsafe_code = "deny"`, без `root`-прав) инспектор локальной машины `SystemDisplayProfile`, который:
1. Собирает и логически категоризирует полную информацию о текущей ОС, ядре, контексте безопасности, графической сессии, оконном сервере / композиторе / альтернативном способе вывода на монитор (DRM/KMS, Framebuffer, Wayland, Xorg, XWayland, Xvnc, Xrdp, Headless/SSH), GPU, подключённых мониторах, шрифтах и библиотеках GUI.
2. Синтезирует наглядное объяснение **«Как работает вывод на экран на этой машине»** (пошаговый пайплайн от ОС и сессии до видеодрайвера и монитора), чтобы после просмотра этих данных пользователь полностью понимал устройство графической подсистемы конкретной машины.
3. Ведёт **прозрачный реестр всех использованных файлов, директорий, узлов `/proc` и `/sys`, сокетов, переменных окружения и проверок (`DataSourceRecord`)** с точными путями, статусом доступа (`Read`, `Found`, `Missing`, `PermissionDenied`, `Empty`, `Unset`), назначением, санитизированным кратким значением и временем выполнения пробы в микросекундах (отладочная информация).
4. Предоставляет единую модель и текстовый/отладочный форматтер для переиспользования в:
   - **вкладке GUI № 2 «Система и дисплей»** (задачи `007` и `025` — 100% DRY);
   - быстром CLI-режиме `display-inspector --system-info` (с флагом `--debug`);
   - будущей команде `display-inspector doctor` (задача `021`) и баг-репорт бандле (задача `017`).

## Требования

### 1. Модели данных и категории в `crates/core/src/system_info.rs` (чистый Rust, без UI-зависимостей)
Спроектировать структурированный снимок `SystemDisplayProfile` с чётким делением на UX-категории:
1. **Сводка пайплайна вывода (`DisplayPipelineSummary`):**
   - итоговый режим отображения (`PrimaryDisplayMethod`: `XorgNative`, `WaylandWithXWayland`, `WaylandNativeOnly`, `RemoteX11Ssh`, `RemoteRdp`, `RemoteVnc`, `VirtualXvfb`, `LinuxKmsDrmConsole`, `LinuxFramebufferConsole`, `HeadlessNoDisplay`, `Unknown`);
   - упорядоченная цепочка шагов `Vec<PipelineStage>` (название шага, обнаруженный компонент, короткое понятное объяснение роли на RU/EN: например, `OS & Kernel` → `Session / Desktop` → `Display Server / Compositor` → `Display Transport & Auth` → `GPU / DRM / Framebuffer` → `Monitors / Outputs`).
2. **Категория 1 — Операционная система и платформа (`OsPlatformInfo`):**
   - дистрибутив (`PRETTY_NAME`, `ID`, `VERSION_ID`, `VERSION_CODENAME` из `/etc/os-release` / `/usr/lib/os-release`, плюс `/etc/astra_version` для Astra Linux);
   - ядро (`/proc/sys/kernel/osrelease`, `/proc/version`, `/proc/cmdline` с маскировкой секретов), архитектура (`std::env::consts::ARCH`), hostname (`/proc/sys/kernel/hostname`), uptime (`/proc/uptime`), init-процесс PID 1 (`/proc/1/comm`);
   - версия `glibc` (безопасное определение без `unsafe` через `/proc/self/maps` / разрешение симлинка `libc.so.6` и/или версию из стандартных путей);
   - среда исполнения: виртуализация / DMI (`/sys/class/dmi/id/sys_vendor`, `/sys/class/dmi/id/product_name`), контейнер (`/.dockerenv`, `/run/.containerenv`, `/proc/1/cgroup`), Snap (`SNAP`), Flatpak (`FLATPAK_ID`).
3. **Категория 2 — Пользователь, права, безопасность и удалённый доступ (`SecurityContextInfo`):**
   - текущий `UID`/`GID` (из `/proc/self/status`), имя пользователя (`USER`/`LOGNAME`), `HOME`, `XDG_RUNTIME_DIR`;
   - параметры монтирования `/proc` (`hidepid=` из `/proc/mounts` или `/proc/self/mountinfo`);
   - модули безопасности (только чтение): Astra **PARSEC** (`/etc/parsec`, `/proc/self/attr/current`), Astra **ЗПС** (`/etc/digsig`), **AppArmor** (`/sys/module/apparmor/parameters/enabled`, `/proc/self/attr/apparmor/current`), **SELinux** (`/sys/fs/selinux/enforce`);
   - удалённые и терминальные сессии (`SSH_CONNECTION`, `SSH_CLIENT`, `SSH_TTY`, `XRDP_SESSION`, `VNCDESKTOP`, `TERM`).
4. **Категория 3 — Графическая сессия, оконный сервер, композитор и сокеты (`DisplayStackInfo`):**
   - релевантные переменные окружения (`XDG_SESSION_TYPE`, `XDG_CURRENT_DESKTOP`, `DESKTOP_SESSION`, `XDG_SESSION_DESKTOP`, `XDG_SEAT`, `XDG_VTNR`, `DISPLAY`, `WAYLAND_DISPLAY`, `XAUTHORITY`, `GDK_BACKEND`, `QT_QPA_PLATFORM`, `SDL_VIDEODRIVER`, `MOZ_ENABLE_WAYLAND`, `ELECTRON_OZONE_PLATFORM_HINT`);
   - запущенные процессы графического стека (безопасное сканирование `/proc/<pid>/comm`, `/proc/<pid>/cmdline`, `/proc/<pid>/exe` с маскировкой чувствительных аргументов): `Xorg`, `Xwayland`, `gnome-shell`, `mutter`, `kwin_wayland`, `kwin_x11`, `fly-wm`, `fly-dm`, `sway`, `Hyprland`, `weston`, `wayfire`, `xfwm4`, `openbox`, `i3`, `Xvnc`, `Xrdp`, `Xvfb`, `gdm3`, `sddm`, `lightdm` с указанием `pid`, роли (`DisplayServer`, `WaylandCompositor`, `WindowManager`, `DisplayManager`, `RemoteDisplayServer`), `comm` и санитизированного `cmdline`;
   - обнаруженные сокеты и точки подключения:
     - `/tmp/.X11-unix/*` (файловые X11-сокеты);
     - `/proc/net/unix` (абстрактные X11-сокеты `@/tmp/.X11-unix/X*` и Wayland-сокеты);
     - `$XDG_RUNTIME_DIR/wayland-*` (сокеты Wayland);
   - кандидаты файлов `XAUTHORITY` (`$XAUTHORITY`, `~/.Xauthority`, `$XDG_RUNTIME_DIR/.mutter-Xwaylandauth.*`, `$XDG_RUNTIME_DIR/xauth_*`, `$XDG_RUNTIME_DIR/gdm/Xauthority`) — статус существования, читаемость, размер в байтах; **байты куки никогда не читаются для вывода и не логируются (ADR-008)!**
5. **Категория 4 — Вывод на монитор: GPU, DRM/KMS, Framebuffer, шрифты и GUI-библиотеки (`GraphicsOutputsInfo`):**
   - узлы устройств `/dev/dri/` (`card*`, `renderD*`) с флагом читаемости;
   - GPU-адаптеры из `/sys/class/drm/card*` (имя карты, драйвер из `device/driver` симлинка, `PCI_ID`/`DRIVER` из `device/uevent`, `vendor`, `device`);
   - мониторы и коннекторы из `/sys/class/drm/card*-*` (`connector_name`, `status`: `connected`/`disconnected`, `enabled`, `dpms`, список/предпочтительный режим из `modes`, наличие и размер `edid`);
   - классические устройства фреймбуфера `/dev/fb*` и `/sys/class/graphics/fb*` (`name`, `virtual_size`, `bits_per_pixel`);
   - директории шрифтов (`/usr/share/fonts`, `/usr/local/share/fonts`, `~/.local/share/fonts`) и проверка наличия системных шрифтов с кириллицей (`DejaVu`, `Liberation`, `PT Sans`, `Ubuntu`, `Astra`);
   - наличие ключевых динамических библиотек для GUI (`libX11.so.6`, `libwayland-client.so.0`, `libxkbcommon.so.0`, `libEGL.so.1`, `libGL.so.1`, `swrast_dri.so` / software fallback) по стандартным каталогам библиотек.
6. **Категория 5 — Реестр использованных файлов, директорий и источников (`DataSourceRecord`) + отладка:**
   - каждая проба регистрирует `DataSourceRecord`:
     - `category: InfoCategory`
     - `kind: DataSourceKind` (`File`, `Directory`, `ProcFs`, `SysFs`, `DeviceNode`, `Socket`, `EnvVar`, `ProcessScan`)
     - `location: String` (точный путь файла/директории или имя переменной, например `/etc/os-release`, `/tmp/.X11-unix`, `/sys/class/drm`, `DISPLAY`)
     - `status: SourceAccessStatus` (`Read`, `Found`, `Missing`, `PermissionDenied`, `Empty`, `Unset`, `Error`)
     - `purpose_en: &'static str` / `purpose_ru: &'static str` (понятное объяснение, зачем читается этот источник)
     - `summary: String` (санитизированная краткая выжимка результата)
     - `duration_us: u64` (время конкретной пробы в микросекундах для Debug Info);
   - агрегированные поля: `collected_at` (формат `YYYY-MM-DD HH:MM:SS`), `total_duration_ms`, счётчики источников по статусам (`read`, `missing`, `denied`), массив `warnings: Vec<String>`.

### 2. Форматирование, экспорт, маскировка секретов и локализация (`RU` / `EN`)
- Единый метод `SystemDisplayProfile::format_human(lang, include_debug)` с аккуратной группировкой по категориям, блоком пайплайна, списком всех файлов/директорий-источников и debug-таймингами проб.
- Функция санитизации секретов в `cmdline` (`password`, `token`, `secret`, `auth`, `cookie`, `key` → `***REDACTED***`) для переиспользования в будущих задачах `005` и `017` (DRY).
- Поддержка `RU` и `EN` через существующий модуль `i18n` (`TextKey`).

### 3. Тонкий CLI-предпросмотр и интеграция со smoke-тестом
- Добавить в `src/cli/mod.rs` флаг `--system-info` (совместим с `--debug`): собирает `SystemDisplayProfile::collect()` и выводит структурированную категоризированную сводку (включая пайплайн вывода и все файлы/директории источников) в `stdout`.
- Интегрировать проверку `bin/display-inspector --system-info --debug` в `scripts/smoke-run.sh` (задача `023`), чтобы инспектор системы проверялся автоматически на каждом коммите.

## Тестирование и критерии приёмки
- [x] Детерминированные юнит-тесты парсеров в `crates/core` на фикстурах (временные директории / мок-данные без зависимости от конкретной машины):
  - парсинг `/etc/os-release` (Ubuntu 24.04/26.04 и Astra Linux 1.7/1.8 с кавычками и комментариями);
  - парсинг `/proc/mounts` (`hidepid=2` / `hidepid=invisible` / без `hidepid`);
  - парсинг `/proc/net/unix` (выделение абстрактных `@/tmp/.X11-unix/X0` и Wayland-сокетов);
  - парсинг `/sys/class/drm` коннекторов (`connected`/`disconnected`, `modes`, `uevent`, `edid`) и `/sys/class/graphics/fb0` (с фильтрацией служебного `fbcon`);
  - классификация `DisplayPipelineSummary` для всех ключевых сценариев (`XorgNative`, `WaylandWithXWayland`, `WaylandNativeOnly`, `RemoteX11Ssh`, `LinuxKmsDrmConsole`, `HeadlessNoDisplay`);
  - маскировка секретов в `cmdline` и отсутствие утечки содержимого `XAUTHORITY`;
  - полнота и корректность `DataSourceRecord` (пути, статусы `Read`/`Missing`/`PermissionDenied`, ненулевой список источников).
- [x] Живой тест `SystemDisplayProfile::collect()` выполняется без ошибок и паник на текущей машине, фиксируя реальные файлы, директории и пайплайн вывода.
- [x] Команда `bin/display-inspector --system-info --debug` проходит в `scripts/smoke-run.sh`.
- [x] Все проверки `./scripts/check.sh` и `pre-commit run --all-files` проходят без предупреждений (`unsafe_code = "deny"`, `unwrap_used = "deny"`, `expect_used = "deny"`).

## Итоги реализации и заметки
- **Модуль `crates/core/src/system_info.rs` (ADR-001, ADR-008, 0 UI-зависимостей, `unsafe_code = "deny"`):**
  - Реализованы 5 категорий (`InfoCategory`): `OsPlatform`, `SecurityAndSession`, `DisplayServerAndStack`, `GraphicsAndMonitors`, `FontsAndLibraries`, плюс синтезированный блок `DisplayPipelineSummary` («Как работает вывод на экран на этой машине» — 6 упорядоченных шагов с понятными пояснениями на `EN` и `RU`).
  - Каждая файловая, каталожная, `/proc`, `/sys`, сокетная и env-проба записывает `DataSourceRecord` с точным путём/ключом, типом (`DataSourceKind`), статусом (`Read`, `Found`, `Missing`, `PermissionDenied`, `Empty`, `Unset`, `Error`), описанием назначения (`EN`/`RU`), санитизированной выжимкой и длительностью пробы в микросекундах (`duration_us`).
  - Добавлена переиспользуемая санитизация секретов `redact_sensitive_cmdline` и строгая гарантия, что содержимое `XAUTHORITY` никогда не читается для вывода и не логируется.
  - Безопасное определение `glibc` через `/proc/self/maps` и разрешение симлинка/баннера без `unsafe` FFI; корректная фильтрация `/sys/class/graphics/fb<N>` (исключая `fbcon`).
- **CLI-предпросмотр (`src/cli/mod.rs`):** добавлен флаг `--system-info` (совместим с `--debug`), автоматически проверяемый в `scripts/smoke-run.sh`.
- **Проверенные команды (2026-12-26):** `./scripts/check.sh` (PASS, 8/8 шагов, 22 unit-теста, включая `--system-info --debug` smoke-run), `pre-commit run --all-files` (PASS, 3/3 хука).
