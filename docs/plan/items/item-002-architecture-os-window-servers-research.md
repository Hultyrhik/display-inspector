# Задача 002: [Архитектура / Исследование] Оконные серверы, библиотеки, совместимость ОС, ADR и превентивный разбор рисков

- **Приоритет:** Критический
- **Статус:** Finished
- **Зависимости:** `001`
- **Блокирует:** начало написания кода в `003`–`010`

## Цель
**До написания кода приложения** собрать и систематизировать в `docs/architecture/` исчерпывающую инженерную документацию и архитектурные решения (ADR) по оконным серверам, протоколам инспекции, системным и Rust-библиотекам, особенностям всех целевых ОС/архитектур и существующим альтернативным инструментам. Цель — превентивно закрыть все конфликты ABI/`glibc`, упаковки `.deb`, прав безопасности PARSEC/Wayland и крайних случаев протокола X11.

## Целевые операционные системы и аппаратная универсальность
Детально разобрать каждую из 4 целевых ОС и требования переносимости:
1. **Astra Linux 1.7 (SE / CE)** — база Debian 10 Buster, старый `glibc` ~2.28, `dpkg` 1.19 (не поддерживает `zstd`-пакеты!), рабочий стол Fly (`fly-wm`), Xorg, подсистема безопасности **PARSEC** (МРД — мандатное управление доступом, МКЦ — мандатный контроль целостности, изоляция `/proc` / `hidepid`), **ЗПС / Digsig** (замкнутая программная среда и подпись ELF/пакетов).
2. **Astra Linux 1.8** — база Debian 12 Bookworm, `glibc` ~2.36, Fly, Xorg и экспериментальный Wayland, обновлённый PARSEC и ЗПС.
3. **Ubuntu 24.04 LTS (Noble)** — `glibc` 2.39, GNOME на Wayland по умолчанию + XWayland, Snap-пакеты по умолчанию (Firefox/Chromium в контейнерах/профилях AppArmor), доступная Xorg-сессия.
4. **Ubuntu 26.04 LTS (Resolute)** — `glibc` 2.40+, GNOME на Wayland с **ленивым запуском XWayland по требованию (`XWayland on-demand` socket activation)**, временные пути куки `/run/user/$UID/.mutter-Xwaylandauth.*` (и `/run/user/$UID/xauth_*` в KDE), статус классической Xorg-сессии.
5. **Переносимость по CPU-архитектурам (Universal Source Portability):** отсутствие `x86_64`-специфичного ассемблера и жёстких предположений о порядке байт, чтобы исходный код без правок собирался не только под `amd64` (`x86_64`), но и под российские и серверные платформы Astra Linux: **`arm64` (`aarch64`, Байкал-М)** и **`e2k` (Эльбрус)**.

## Объём исследования и ожидаемые артефакты (`docs/architecture/`)
Рекомендуемая модульная структура (строго DRY/KISS, с таблицами и Mermaid-диаграммами):

1. `docs/architecture/README.md`:
   - оглавление, реестр принятых архитектурных решений (**ADR-001 … ADR-008**) и диаграмма слоёв:
     - `core` (модель данных, `DisplayBackend`, `SessionController`, детектор утечек, `HistoryBuffer`, экспорт, `InspectorError`, `i18n`, `tracing`-кольцо — **ноль зависимостей от UI-крейтов**);
     - `cli` (аргументы `clap`, неинтерактивный режим и TUI `ratatui`/`crossterm`);
     - `gui` (единый бинарник `--gui`, фоновый поток опроса, `dlopen`-загрузка системных графических библиотек + software fallback).
2. `docs/architecture/os-matrix.md`:
   - сравнительная матрица Astra Linux 1.7, Astra Linux 1.8, Ubuntu 24.04, Ubuntu 26.04:
     - версии `glibc`, `dpkg` (поддерживаемые алгоритмы сжатия `.deb`: **`xz`/`gzip` vs несовместимый с Astra 1.7 `zstd`!**), `Xorg`, `XWayland`, `Mesa`, ядро Linux (наличие `drm-memory-*` в `/proc/<pid>/fdinfo`);
     - пути размещения `XAUTHORITY` в разных DM/композиторах (`~/.Xauthority`, `/run/user/$UID/.mutter-Xwaylandauth.*`, `/run/user/$UID/xauth_*`, `/run/user/$UID/gdm/Xauthority`, `/var/run/lightdm/...`, пути Fly DM в Astra Linux);
     - влияние PARSEC (разные уровни секретности/целостности), AppArmor, Snap/Flatpak PID-неймспейсов и ЗПС (`astra-digsig-control`).
3. `docs/architecture/window-servers-and-protocols.md`:
   - **Xorg / X11:**
     - расширение **`XRes` v1.0 и v1.2**: конвейерный (pipelined) запрос `QueryClientIds` (`LocalClientPID` через ядро `SO_PEERCRED`), `QueryClientResources`, `QueryClientPixmapBytes`, `QueryResourceBytes`, кэширование `GetAtomName` (`AtomCache`);
     - почему `XRes` v1.2 `LocalClientPID` (`SO_PEERCRED`) **всегда приоритетнее** оконного свойства `_NET_WM_PID` (в Flatpak/Docker с собственным PID-namespace `_NET_WM_PID` часто равен `2`, что на хосте соответствует потоку ядра `kthreadd`!);
     - математика **29-битного пространства XID** (`0x1FFF_FFFF`, резерв слота `0` под сам сервер, расчёт реального `MaxClients` и размера пула XID клиента из `resource_id_mask`);
     - все типы серверных объектов (`Window`, `Pixmap`, `GC`, `Font`, `Cursor`, `Colormap`, `Picture`, `GlyphSet`, `PictFormat`, `ShmSeg`, `Damage`, `Fence`, `SyncCounter`, `PassiveGrab` и др.) и ограничения `XResQueryResourceBytes` (почему для `Cursor` на части серверов возвращается `0` байт и почему детектор обязан опираться и на `count`, и на `bytes`);
     - **4 реальных механизма утечек ресурсов после остановки приложения:**
       1. `SetCloseDownMode(RetainPermanent / RetainTemporary)` (и потеря/кэширование PID после закрытия сокета);
       2. Унаследованный дочерним процессом файловый дескриптор X11-сокета без `FD_CLOEXEC` (главный процесс завершился, но ядро не закрыло сокет и Xorg не вызвал `DestroyAll`);
       3. Зависший процесс в состоянии `Z` (zombie), `T` (stopped) или `D` (uninterruptible GPU sleep), удерживающий открытый сокет;
       4. Удержание ссылок (`refcnt > 0`) или прокси-объектов `Pixmap`/`Picture` на стороне оконного менеджера / композитора (`fly-wm`, `mutter`, `xfwm4`, `picom`);
     - защита от **гонки переиспользования PID (PID Reuse)** в Linux через пару `(pid, starttime_ticks)` из `/proc/<pid>/stat` (с правилом безопасного парсинга `comm` через поиск последней скобки `rfind(')')`);
     - расширение **`RECORD`**: обязательная двухсоединительная схема (`Data Connection` для блокирующего потока `RecordEnableContext` + `Control Connection` для `RecordDisableContext`, чтобы исключить дедлок при остановке трассировки).
   - **XWayland (включая `on-demand` в Ubuntu 26.04):** поведение сокета `/tmp/.X11-unix/X*` до старта первого X11-приложения (чтобы сам `display-inspector` понимал, запущен ли уже процесс `Xwayland`, и не вводил пользователя в заблуждение пустой таблицей).
   - **Wayland (нативные клиенты):** модель изоляции Wayland, легальный сбор списка нативных Wayland-клиентов через `/proc/<pid>/fd` (сокеты `wayland-*`) и GPU-памяти через `/proc/<pid>/fdinfo` (`DRM/GEM/DMA-BUF`), честная гибридная стратегия UX.
4. `docs/architecture/libraries-and-alternatives.md`:
   - обзор альтернатив (`xrestop`, `xlsclients`, `xwininfo`, `xprop`, `x11trace`/`xtrace`, `lsof`, `drm_info`, `nvtop`) — их слепые зоны (ошибки на контейнерах, отсутствие post-exit детектора, отсутствие истории 10 000 записей и GUI) и лучшие практики;
   - обоснованный выбор Rust-стека (KISS, MIT/Apache-2.0 совместимые лицензии без GPL-заражения):
     - X11: pure-Rust `x11rb` (поддержка `res`, `record`, `randr`, `xfixes`, `shm`, `render`, таймауты на `RustConnection` сокете, **нулевая зависимость от `libxcb.so`/`libX11.so`**);
     - CLI/TUI: `clap` (+ `clap_complete`, `clap_mangen`) + `ratatui` + `crossterm`;
     - GUI в **едином бинарнике**: выбор фреймворка (`eframe`/`egui` и альтернативы) с жёстким требованием **загрузки системных графических библиотек исключительно через `dlopen` в рантайме только при флаге `--gui`** (чтобы ELF `DT_NEEDED` содержал только базовую `glibc` 2.28 и CLI запускался на голом headless-сервере без установленного X11/Mesa!), плюс проверка software rendering (`llvmpipe` / CPU-бекенд) для VM/RDP/VNC и встроенной поддержки кириллицы.
5. `docs/architecture/risks-and-packaging.md`:
   - стратегия сборки универсального бинарника `glibc <= 2.28` (контейнер Debian 10 / `cargo-zigbuild`) и упаковки `.deb` с обязательным **`dpkg-deb --root-owner-group -Zxz`**;
   - предотвращение зависания инспектора на полузависшем Xorg (таймауты чтения/записи сокета);
   - учёт собственного соединения `[self]` (Observer Effect) и бережное отношение к лимиту `MaxClients`;
   - бюджет памяти `HistoryBuffer` (< 5 МиБ на 10 000 записей за счёт интернирования типов ресурсов и `Arc` для статики процесса);
   - матрица работы через SSH, при 0/1/2+ дисплеях, выключенных мониторах, в VM, RDP (`xrdp`) и VNC (`Xvnc`).

## Критерии приёмки
- [x] В `docs/architecture/` созданы все 5 документов с Mermaid-диаграммами, таблицами совместимости и пронумерованными ADR.
- [x] Однозначно зафиксирован стек крейтов, стратегия `dlopen` + software fallback для единого бинарника, формат версионирования `0.1+` и упаковка `.deb` (`glibc <= 2.28`, сжатие `xz`).
- [x] Для каждого выявленного риска (включая `zstd` в `.deb`, PID-reuse, `_NET_WM_PID` в контейнерах, `rfind(')')` в `/proc/pid/stat`, 29-битный `MaxClients`, блокирующий `RECORD`, таймауты сокета и кириллицу в GUI) описана точная мера защиты.
- [x] Все относительные ссылки между документами валидны.

## Проверка
- Проверить наличие и связность всех файлов `docs/architecture/*.md` и корректность всех ссылок.
- Сверить совместимость выбранных подходов со всеми задачами `003`–`022`.

## Результаты и верификация
- Созданы документы:
  - [`docs/architecture/README.md`](../../architecture/README.md) — диаграмма слоёв (`core` / `cli` / `gui`), границы feature-флагов и реестр решений `ADR-001`…`ADR-008`.
  - [`docs/architecture/os-matrix.md`](../../architecture/os-matrix.md) — сравнительная матрица Astra Linux 1.7/1.8, Ubuntu 24.04/26.04 (включая GNOME 50 Wayland-only и `XWayland on-demand`), пути `XAUTHORITY`, PARSEC/ЗПС/AppArmor/Snap/Flatpak и переносимость на `amd64`/`arm64`/`e2k`.
  - [`docs/architecture/window-servers-and-protocols.md`](../../architecture/window-servers-and-protocols.md) — `XRes` v1.0/v1.2, `LocalClientPID` vs `_NET_WM_PID`, 29-битный `MaxClients`, защита от PID-reuse и `rfind(')')`, 4 post-exit сценария утечек, rolling-floor детектор, двухсоединительный `RECORD`, `XWayland on-demand` и Wayland/`fdinfo`/`DMA-BUF`.
  - [`docs/architecture/libraries-and-alternatives.md`](../../architecture/libraries-and-alternatives.md) — сравнение альтернатив, MIT-совместимый стек (`x11rb`, `clap`, `ratatui`, `crossterm`, `eframe`/`egui` + `glow`), `dlopen`-загрузка GUI с `llvmpipe`/software fallback и стратегия кириллицы/HiDPI.
  - [`docs/architecture/risks-and-packaging.md`](../../architecture/risks-and-packaging.md) — сборка `glibc <= 2.28`, `.deb` с `dpkg-deb --root-owner-group -Zxz`, реестр рисков, бюджет памяти `HistoryBuffer` (`< 5 МиБ` на 10 000 записей) и матрица SSH/0-1-2+ дисплеев/VM/RDP/VNC.
- Автоматическая проверка всех 5 файлов: все относительные ссылки валидны, trailing whitespace отсутствует, каждый файл оканчивается одним переносом строки, блоки кода сбалансированы.
- Подтверждена согласованность решений с требованиями задач `003`–`022`.
