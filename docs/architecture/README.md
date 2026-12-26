# Архитектура `display-inspector`

Документация этого раздела фиксирует инженерную базу проекта **до начала написания кода** (задача `002`) и служит единым источником истины для задач `003`–`022`.

## Содержание

1. **[README.md](README.md)** (этот файл) — обзор слоёв, границ ответственности и реестр принятых архитектурных решений (**ADR-001 … ADR-008**).
2. **[os-matrix.md](os-matrix.md)** — сравнительная матрица Astra Linux 1.7/1.8 и Ubuntu 24.04/26.04, `glibc`/`dpkg`/`zstd`, пути `XAUTHORITY`, PARSEC/AppArmor/Snap/Flatpak/ЗПС и переносимость на `amd64`/`arm64`/`e2k`.
3. **[window-servers-and-protocols.md](window-servers-and-protocols.md)** — Xorg/X11 (`XRes` v1.0/v1.2, `LocalClientPID`, 29-битный XID, 4 механизма post-exit утечек, rolling-floor, защита от PID-reuse, двухсоединительный `RECORD`), `XWayland on-demand` и нативные Wayland-клиенты (`fd`/`fdinfo`).
4. **[libraries-and-alternatives.md](libraries-and-alternatives.md)** — обзор существующих утилит (`xrestop`, `xlsclients`, `xwininfo`, `xprop`, `x11trace`, `lsof`, `drm_info`, `nvtop`), обоснованный выбор Rust-стека, `dlopen`-загрузка GUI с software fallback и стратегия кириллицы.
5. **[risks-and-packaging.md](risks-and-packaging.md)** — сборка под `glibc <= 2.28`, упаковка `.deb` с `-Zxz`, таймауты сокета, Observer Effect (`[self]`), бюджет памяти `HistoryBuffer` (< 5 МиБ на 10 000 записей) и матрица SSH / 0-1-2+ дисплеев / VM / RDP / VNC.

---

## Диаграмма слоёв и зависимостей

Принцип **однонаправленных зависимостей**: `cli`, `gui` и вспомогательные режимы зависят только от `core`. Ядро `core` не имеет ни одной зависимости от UI-крейтов (`ratatui`, `crossterm`, `egui`, `eframe`, `winit`, `clap`).

```mermaid
flowchart TD
    subgraph BIN["Единый бинарник: display-inspector (MIT, glibc <= 2.28)"]
        direction TB
        MAIN["Точка входа main.rs\nМаршрутизация: TUI / CLI / --gui / doctor / demo-leak"]
        CLI["Слой cli\nclap (+ completions, manpage), ratatui + crossterm,\nTerminalGuard, BrokenPipe-safe, NO_COLOR / --ascii"]
        GUI["Слой gui (feature = \"gui\", default)\neframe / egui + glow (dlopen-only + software fallback),\nworker thread, кириллица, LTTB-график, 10k таблица"]

        subgraph CORE["Слой core (0 UI-зависимостей, #![deny(unwrap_used, expect_used)], unsafe_code = deny)"]
            direction TB
            SC["SessionController\nMode::AppList (строго вручную) <-> Mode::AppWatch (1 с Instant)"]
            HB["HistoryBuffer (VecDeque, 10 000, newest-first)\nArc(ProcessStaticMeta) + ResourceTypeId(u16) (< 5 МиБ)"]
            LD["LeakDetector\n4 post-exit сценария + rolling-floor + (pid, starttime_ticks)"]
            BE["DisplayBackend trait\nX11Backend (x11rb, AtomCache, 3s timeout) | MockBackend\n/proc DRM/DMA-BUF + Wayland | Dual-Conn RECORD"]
            AUTH["Discovery & XAUTHORITY\n/tmp/.X11-unix, /proc/net/unix, Mutter/KDE/Fly, SSH-детект"]
            EXP["Exporters & Redaction\nАтомарный .txt (далее JSON/CSV/bundle), маскировка секретов"]
            CROSS["Сквозной фундамент (с задачи 003)\nInspectorError (3 блока) | DebugLogBuffer (tracing) | i18n (RU/EN)"]
        end

        MAIN --> CLI
        MAIN --> GUI
        CLI --> SC
        GUI --> SC
        SC --> HB
        SC --> LD
        SC --> BE
        BE --> AUTH
        SC --> EXP
        CLI --> CROSS
        GUI --> CROSS
        SC --> CROSS
    end
```

### Границы модулей и feature-флагов

- **`default = ["gui"]`**: релизный артефакт всегда содержит CLI, TUI, GUI, `doctor` и `demo-leak` в **едином исполняемом файле** `display-inspector`.
- **`--no-default-features`**: headless-сборка только с `core` + `cli` (без зависимости от `eframe`/`egui`/`winit`), проверяется в CI и `scripts/check.sh` для гарантии чистоты границ слоёв и возможности сборки на сверхминимальных системах (например, ранние порты на `e2k`).
- **Потоковая модель GUI:** GUI запускает `SessionController` и `DisplayBackend` в выделенном worker-thread с ограниченными каналами команд/снимков и сигналом перерисовки; главный UI-поток никогда не выполняет блокирующих операций I/O.

---

## Реестр принятых архитектурных решений (ADR)

| ADR | Название | Решение | Обоснование | Влияние на задачи |
|---|---|---|---|---|
| **ADR-001** | Строгое разделение `core` / `cli` / `gui` | Однонаправленная архитектура: вся бизнес-логика, `SessionController`, детектор утечек, история, экспорт, ошибки, `tracing`-кольцо и `i18n` живут в `core` без UI-зависимостей; `cli` и `gui` — тонкие адаптеры. | Исключает расхождение логики ручного списка / 1-с тикера / порядка истории между CLI и GUI; позволяет тестировать 90% логики детерминированно через `MockBackend`. | `003`–`022` |
| **ADR-002** | Pure-Rust X11 (`x11rb`) с явными таймаутами сокета | Для работы с X11 использовать `x11rb` (`features = ["res", "record", "randr", "render", "shm", "xfixes"]`) без линковки с `libX11.so`/`libxcb.so`; на нижележащем сокете (`UnixStream`/`TcpStream`) обязательно выставлять таймауты чтения/записи (`3s` по умолчанию). | Нулевые C-зависимости X11 в `DT_NEEDED`, конвейерная (pipelined) отправка запросов для опроса за миллисекунды, отсутствие вечного зависания на GPU-hang Xorg. | `004`, `010`–`012`, `014`, `015`, `020` |
| **ADR-003** | Единый бинарник с `dlopen`-GUI и software fallback | Выбрать `eframe`/`egui` + `egui_extras` + `egui_plot` поверх `glow` (`glutin`/`winit` с `x11-dl` и `wayland-dlopen`); системные `.so` (`libX11`, `libwayland-client`, `libxkbcommon`, `libEGL`/`libGL`) загружаются исключительно через `dlopen` в момент запуска `--gui`. При отсутствии GPU используется программный рендер (`llvmpipe`/Mesa `swrast`). | CLI работает на голых headless-серверах по SSH без установленных GUI-пакетов; GUI работает в VM, `xrdp` и `Xvnc`. Инвариант автоматически проверяется в CI через `readelf -d`. | `003`, `007`, `008`, `020`, `021` |
| **ADR-004** | Единый `SessionController` и компактный `HistoryBuffer` (< 5 МиБ) | Режим `AppList` архитектурно не имеет таймера (только ручное обновление); `AppWatch` использует монотонный `std::time::Instant` с шагом `1s` без «шторма догоняющих тиков». Буфер на `10 000` записей хранит новейшую запись по индексу `0`, использует `Arc<ProcessStaticMeta>` и интернированный `ResourceTypeId(u16)`. | Предотвращает дрейф от NTP, утечки памяти и фрагментацию кучи (> 250 000 лишних аллокаций), сохраняет всю историю при обрыве связи с сервером. | `005`–`007`, `013`, `020`, `022` |
| **ADR-005** | Приоритет `SO_PEERCRED` (`XRes` v1.2) и защита от PID-reuse | Основной источник PID — `XRes` v1.2 `LocalClientPID` (транслируемый ядром через `SO_PEERCRED`). `_NET_WM_PID` используется только как fallback при `pid > 2` и совпадении хоста. Жизнь процесса идентифицируется парой `(pid, starttime_ticks)` из `/proc/<pid>/stat` (парсинг через `rfind(')')`). | Устраняет критический баг контейнеров Flatpak/Docker (`_NET_WM_PID == 2`, т. е. `kthreadd` на хосте!), гонки переиспользования PID и сдвиг столбцов при пробелах/скобках в `comm`. | `004`, `010`, `015`, `022` |
| **ADR-006** | Сквозной фундамент надёжности и i18n с первого дня | В `core` задачи `003` сразу вводятся: трёхуровневый `InspectorError` → `ErrorReport` (Что / Почему / Как исправить), in-memory кольцевой `DebugLogBuffer` для `tracing` (ноль вывода в `stderr` поверх TUI), и типобезопасный словарь `TextKey` (`RU`/`EN`). В `gui` (`007`) с первого дня встраивается поддержка кириллицы. | Предотвращает переписывание UI и обработчиков ошибок на этапах `019`–`020` и устраняет «квадраты» `□□□` в русских заголовках окон на Astra Linux. | `003`–`022` |
| **ADR-007** | Универсальный `.deb`: `glibc <= 2.28`, сжатие `xz` и инжект версии `0.<N>` | Релизный бинарник собирается с базовой ABI `glibc <= 2.28` (контейнер Debian 10 Buster или `cargo-zigbuild`), упаковывается `dpkg-deb --root-owner-group -Zxz`, проверяется через `readelf -V`, `readelf -d`, `ar t` и контейнерный smoke-тест. Версия `0.1`, `0.2`, … инжектится через `DISPLAY_INSPECTOR_VERSION`. | Ubuntu 24/26 по умолчанию пакуют `.deb` в `zstd`, который `dpkg` 1.19 в Astra Linux 1.7 не умеет распаковывать. Переменная окружения исключает лишние коммиты в `main`. | `003`, `008` |
| **ADR-008** | Безопасность по умолчанию, `[self]` и MIT-гигиена | Работа без `root`-прав; маркировка собственных соединений `[self]` и исключение их из ложных тревог; обязательная маскировка секретов `cmdline` и куки `XAUTHORITY` в логах/экспорте; запрет `unwrap`/`expect` в `core` и минимизация `unsafe`; лицензионный гейт `cargo-deny` (совместимость с MIT). | Защищает чувствительные данные пользователей, соблюдает границы PARSEC/AppArmor/ЗПС и предотвращает случайное затягивание GPL/AGPL зависимостей. | `003`–`022` |

### Принятая стратегия версионирования

- В `Cargo.toml` хранится валидная SemVer-версия `0.1.0` (требование Cargo).
- Вспомогательная функция `core::app_version()` читает `option_env!("DISPLAY_INSPECTOR_VERSION")` и при её отсутствии возвращает `env!("CARGO_PKG_VERSION")`.
- Релизный CI (задача `008`) вычисляет следующий тег `v0.<N>` (`v0.1` → `v0.2` → … → `v0.10`), передаёт `DISPLAY_INSPECTOR_VERSION=0.<N>` в сборку и подставляет `Version: 0.<N>` в `DEBIAN/control`.

### Соответствие требованиям проекта

| Требование | Где зафиксировано |
|---|---|
| Совместимость Astra 1.7/1.8, Ubuntu 24.04/26.04, `amd64`/`arm64`/`e2k` | [os-matrix.md](os-matrix.md) |
| `XRes` v1.0/v1.2, 29-бит XID, 4 post-exit утечки, rolling-floor, `RECORD`, Wayland | [window-servers-and-protocols.md](window-servers-and-protocols.md) |
| Альтернативы, выбор Rust-крейтов, `dlopen` + software fallback, кириллица | [libraries-and-alternatives.md](libraries-and-alternatives.md) |
| `.deb` `-Zxz`, `glibc <= 2.28`, таймауты, `[self]`, < 5 МиБ, SSH/VM/RDP/VNC | [risks-and-packaging.md](risks-and-packaging.md) |
