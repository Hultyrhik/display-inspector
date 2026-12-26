# display-inspector

Автономная production-ready утилита на **Rust** (**CLI + TUI + GUI в едином бинарном файле**) для инспекции клиентов оконных серверов Linux (**Xorg / X11**, **XWayland**, с диагностикой среды **Wayland** и GPU-буферов), поиска утечек серверных ресурсов в реальном времени и **после завершения процесса**, а также визуального анализа окон, пиксмапов и курсоров.

---

## Ключевые преимущества

- **Единый автономный бинарник без жёстких GUI-зависимостей:** инспекция X11 работает через pure-Rust `x11rb` и `/proc` без линковки к `libX11.so` / `libxcb.so`. Режим `--gui` загружает графические библиотеки динамически (`dlopen`) с программным fallback (`llvmpipe`), поэтому CLI/TUI гарантированно запускается даже на минимальном сервере по SSH.
- **Многоуровневый детектор утечек:**
  - *в реальном времени:* алгоритм «нижней полки» (rolling floor) ловит непрерывные и ступенчатые утечки `Cursor`, `Pixmap`, `GC`, `Window` без ложных срабатываний на кэшах рендера;
  - *после остановки процесса:* отслеживает `SetCloseDownMode(RetainPermanent/RetainTemporary)`, унаследованные X11-сокеты без `FD_CLOEXEC`, `Zombie`/`D`-состояния и удержание ссылок композитором/WM.
- **История и экспорт:** кольцевой буфер до **10 000 записей** (< 5 МиБ RAM), **новейшая запись всегда сверху**, таймстампы с точностью до секунды (`YYYY-MM-DD HH:MM:SS`), скрытие/очистка неизменившихся снимков и атомарный экспорт в `.txt`.
- **Визуальный инспектор элементов (1:1):** захват окон, отдельных `Pixmap` и активного курсора (RGBA), группировка дубликатов утечек и просмотр в режиме «Как выглядят утекающие элементы».
- **Безопасность по умолчанию:** работа без `root`, защита от переиспользования PID через `(pid, starttime)`, маркировка собственных соединений `[self]`, таймауты сокетов X11 и маскировка секретов при экспорте.

## Матрица совместимости

| ОС | `glibc` | Окружение / Особенности | Оконные серверы | Статус |
| --- | --- | --- | --- | --- |
| **Astra Linux 1.7** | 2.28 | Fly, PARSEC / МРД / МКЦ / ЗПС, `dpkg` 1.19 (`-Zxz`) | Xorg / X11 | Поддерживается (`.deb` `amd64`) |
| **Astra Linux 1.8** | 2.36 | Fly, PARSEC / ЗПС | Xorg / X11, XWayland | Поддерживается (`.deb` `amd64`) |
| **Ubuntu 24.04 LTS** | 2.39 | GNOME / Wayland | XWayland, Xorg / X11, диагностика Wayland | Поддерживается (`.deb` `amd64`) |
| **Ubuntu 26.04 LTS** | ≥ 2.39 | GNOME / Wayland (XWayland on-demand) | XWayland, Xorg / X11, диагностика Wayland | Поддерживается (`.deb` `amd64`) |

**Архитектуры:** готовый `.deb`-пакет публикуется для `amd64`; исходный код переносим и собирается из исходников на `arm64` (в т.ч. Байкал-М) и `e2k` (Эльбрус).

---

## Quickstart (быстрый старт за 60 секунд)

### 1. Установка из GitHub Releases (`.deb`)

Скачайте `display-inspector_<VER>_amd64.deb` и `SHA256SUMS` со страницы **GitHub Releases**, проверьте контрольную сумму и установите пакет:

```bash
sha256sum -c SHA256SUMS --ignore-missing
sudo apt install ./display-inspector_*_amd64.deb

display-inspector --version
man display-inspector
```

### 2. Сборка из исходников

```bash
./scripts/bootstrap-dev.sh
source "$HOME/.cargo/env"   # если rustup был установлен впервые
cargo build --release
make deb
```

Для установки всех системных зависимостей разработки на Ubuntu 24.04 / 26.04 одной командой используйте `make install-dependencies`, а для проверки окружения — `make check-dependencies`. Для локальной сборки `.deb` с совместимостью под Astra Linux 1.7 (`glibc <= 2.28`, требуются `zig` и `cargo-zigbuild`) выполните:

```bash
make deb ARGS="--zigbuild --lintian"
```

### 3. Основные сценарии запуска

```bash
# Интерактивный TUI-список всех клиентов (ручное обновление)
display-inspector

# Мгновенный регистронезависимый поиск приложения (автообновление раз в 1 с)
display-inspector -a firefox

# Разрешение конфликтов при нескольких одноимённых клиентах
display-inspector -a firefox --pid 12345
display-inspector -a firefox --id 0x00400000

# Разовый снимок и расширенная отладка (удобно для SSH и скриптов)
display-inspector -a myapp --once --debug
display-inspector --leaks-only --once

# Сохранение истории мониторинга в .txt
display-inspector -a demo --pid 12345 -o report.txt

# Запуск графического интерфейса (единый бинарник, или через ярлык в меню)
display-inspector --gui

# Полный профиль ОС, графического стека, пайплайна вывода и источников данных
display-inspector --system-info --debug

# Список всех найденных X11 / XWayland / SSH / Wayland дисплеев (без пробуждения спящего XWayland)
display-inspector --list-displays

# Подключение к конкретному дисплею и явному файлу куки XAUTHORITY
display-inspector --display :0 --xauthority /run/user/$(id -u)/.mutter-Xwaylandauth.XXXXXX

# Разовая проба X11-дисплея и захват визуальных элементов (1:1 PNG)
display-inspector --probe-display --display :99
display-inspector -a demo --inspect-visual --dump-visual ./visual-dump

# Генерация автодополнений shell (bash, zsh, fish)
display-inspector completions bash
```

### 4. Самопроверка детектора утечек за 10 секунд (`demo-leak`)

Встроенная подкоманда `demo-leak` позволяет мгновенно воспроизвести утечку и проверить её обнаружение в соседнем терминале или в `--gui`:

```bash
# Терминал 1: утечка 30 курсоров по 5 шт/с с удержанием 5 с
display-inspector demo-leak --resource cursor --count 30 --rate 5 --hold-seconds 5

# Терминал 2: наблюдение за утечкой в реальном времени
display-inspector -a demo-leak --debug
```

Другие полезные режимы `demo-leak` (подробно — `display-inspector demo-leak --help`):
- `--resource <cursor|pixmap|gc|window|mixed>` и `--pixmap-size 64x64`;
- `--staircase-interval-secs <S>` — ступенчатые всплески утечки;
- `--retain-after-exit` — вызов `SetCloseDownMode(RetainPermanent)` (утечка после выхода процесса);
- `--inherit-fd-seconds <S>` — удержание унаследованного X11-сокета после выхода;
- `--cleanup` — эталонный «здоровый» клиент (корректно освобождает все ресурсы);
- `--cleanup-xid <XID>` — очистка сохранённого слота клиента.

---

## Режимы обновления и горячие клавиши

| Параметр | Режим списка (`AppList`) | Режим выбранного приложения (`AppWatch`) |
| --- | --- | --- |
| Автообновление | **Выключено** (строго вручную) | **Включено**, монотонно раз в **1 с** |
| Как обновить вручную | `r` / `F5` (или кнопка `Refresh` в GUI) | `r` / `F5` (немедленный внеочередной опрос) |
| История записей | — | До **10 000 записей**, **новейшая всегда сверху** |
| Формат времени | `YYYY-MM-DD HH:MM:SS` | `YYYY-MM-DD HH:MM:SS` |
| Экспорт | — | Все записи в `.txt` (`w`/`e` или кнопка в GUI) |

### Горячие клавиши TUI

| Контекст | Клавиша | Действие |
| --- | --- | --- |
| Глобально | `q` / `Ctrl+C` | Выход (с гарантированным восстановлением терминала) |
| Глобально | `d` | Показать / скрыть отладочную панель (`Debug Info` и тайминги) |
| Глобально | `D` | Открыть селектор обнаруженных дисплеев и переключиться на лету |
| Глобально | `?` | Открыть / закрыть справку |
| Список (`AppList`) | `r` / `F5` | Ручное обновление списка клиентов |
| Список (`AppList`) | `↑`/`↓` (`k`/`j`), `PgUp`/`PgDn`, `Home`/`End` | Навигация по таблице |
| Список (`AppList`) | `/` | Интерактивный поиск по имени / `WM_CLASS` / заголовку |
| Список (`AppList`) | `l` | Фильтр «только утечки / осиротевшие» (исключает `[self]`) |
| Список (`AppList`) | `s` / `S` | Сменить колонку сортировки / направление (`asc`/`desc`) |
| Список (`AppList`) | `Enter` | Открыть выбранное приложение в режиме слежения (`AppWatch`) |
| Слежение (`AppWatch`) | `Esc` / `Backspace` | Вернуться к списку приложений |
| Слежение (`AppWatch`) | `p` / `Space` | Пауза / возобновление автообновления `1 с` |
| Слежение (`AppWatch`) | `r` / `F5` | Внеочередной опрос прямо сейчас |
| Слежение (`AppWatch`) | `c` | Скрыть / показать неизменившиеся снимки истории |
| Слежение (`AppWatch`) | `X` | Удалить неизменившиеся снимки (с подтверждением) |
| Слежение (`AppWatch`) | `w` / `e` | Экспортировать историю снимков в `.txt` |

Поддержка legacy-терминалов: флаги `--color <auto|always|never>`, `--ascii` и переменная `NO_COLOR`.

---

## Архитектура и компоненты

```mermaid
flowchart TD
    subgraph OS["Окружение Linux (Xorg / XWayland / Wayland / /proc)"]
        X11["X11-сокет / XRes v1.2 / XComposite / XFixes"]
        PROC["/proc/<pid> (stat, cmdline, fd, status)"]
    end

    subgraph Core["crates/core (display-inspector-core, без UI-зависимостей)"]
        BE["X11Backend (pure-Rust x11rb, таймауты, AtomCache)"]
        LEAK["LeakDetector (rolling floor + 4 post-exit сценария)"]
        SYS["SystemDisplayProfile (ОС, стек, источники)"]
        VIS["VisualCapture (1:1 RGBA windows/pixmaps/cursor, PNG)"]
        FIX["fixtures (валидные/утекающие/невалидные сценарии)"]
        SESS["SessionController & HistoryBuffer (10 000 записей, < 5 МиБ)"]
        EXP["Export (.txt, атомарный, маскировка секретов)"]
    end

    subgraph Front["Единый бинарник src/ (display-inspector)"]
        CLI["cli / TUI (ratatui, TerminalGuard, completions, manpage)"]
        GUI["gui (eframe/egui + glow, dlopen + software fallback)"]
    end

    X11 --> BE
    PROC --> BE
    PROC --> SYS
    X11 --> VIS
    BE --> LEAK
    LEAK --> SESS
    SESS --> EXP
    SESS --> CLI
    SESS --> GUI
    SYS --> CLI
    SYS --> GUI
    VIS --> CLI
    VIS --> GUI
    FIX --> CLI
```

- **`crates/core` (`display-inspector-core`):** UI-независимое ядро. Содержит конвейерный pure-Rust опрос `x11rb` (`XRes` v1.2/v1.0) с таймаутами на сокете и `AtomCache`, защиту от переиспользования PID по `(pid, starttime)` из `/proc/<pid>/stat`, маркировку собственных соединений `[self]`, детектор утечек (4 сценария post-exit и rolling floor), инспектор ОС/стека/источников (`system_info.rs`), захват визуальных элементов 1:1 RGBA + PNG-кодировщик без внешних зависимостей (`visual.rs`), а также библиотеку эталонных фикстур (`fixtures.rs`) для `demo-leak` и `test-app`. В `core` запрещены `unwrap()`/`expect()`.
- **`SessionController` & `HistoryBuffer`:** единая логика режимов (`AppList` без автотаймера и `AppWatch` с монотонным 1-секундным тикером), компактное хранение до 10 000 записей (< 5 МиБ RAM, newest-first), скрытие/удаление неизменившихся снимков и потоковый атомарный экспорт в `.txt` с очисткой чувствительных данных.
- **`src/cli` (CLI и TUI):** `clap`-интерфейс, разрешение конфликтов `-a` (`--pid`/`--id`), интерактивный `ratatui` TUI с `TerminalGuard` (корректное восстановление терминала при сигналах и обрыве SSH), поддержка `NO_COLOR`/`--ascii`, генерация completions (`bash`/`zsh`/`fish`) и man-страницы (`--generate-manpage <DIR>`).
- **`src/gui` (GUI):** графический интерфейс на `eframe`/`egui` + `glow` с `dlopen`-загрузкой библиотек (0 жёстких GUI-зависимостей в `DT_NEEDED`), программным fallback для VM/RDP/VNC, встроенным кириллическим шрифтом `DejaVuSansMono.ttf`, масштабом по умолчанию 150% без горизонтального скролла, верхними вкладками («Приложения» и «Система и дисплей»), виртуализацией 10 000 строк, графиком с O(N) min/max-даунсэмплингом и визуальным инспектором элементов 1:1.

### CI/CD и упаковка `.deb`

- Каждый `push` в `main` (без `[skip release]` в сообщении коммита) запускает [`.github/workflows/release.yml`](.github/workflows/release.yml) (также доступен ручной запуск через `workflow_dispatch`).
- Версия увеличивается автоматически скриптом [`scripts/next-version.sh`](scripts/next-version.sh) (`0.1` → `0.2` → … → `0.10`, только минорный номер).
- Сборка выполняется через `cargo-zigbuild` (`glibc <= 2.28` для совместимости с Astra Linux 1.7), упаковка — через `dpkg-deb --root-owner-group -Zxz` (без `zstd`, который не поддерживается `dpkg` 1.19 в Astra 1.7).
- Проверки [`scripts/verify-binary-abi.sh`](scripts/verify-binary-abi.sh) и матрица установки в контейнерах `debian:10`, `debian:12`, `ubuntu:24.04`, `ubuntu:rolling` гарантируют совместимость до публикации.
- Публикация в GitHub Releases атомарна (draft → загрузка `.deb`, `-src.tar.gz`, `SHA256SUMS` → проверка → publish).

Локальные команды сборки (результат сохраняется в `dist/`):

```bash
make next-version    # Показать следующую автоверсию
make deb             # Собрать .deb (-Zxz) и проверить ABI/структуру пакета
make src-archive     # Собрать архив исходников и обновить dist/SHA256SUMS
make verify-abi      # Проверить DT_NEEDED и версии GLIBC у bin/display-inspector
```

### Качество и разработка

```bash
make check           # Полный прогон ./scripts/check.sh (fmt, clippy, тесты, ссылки, сборка, smoke)
make fmt             # Автоформатирование (cargo fmt)
make lint            # Строгий clippy (all-features и headless no-default-features)
make test            # Все юнит- и интеграционные тесты workspace
make install-hooks   # Подключить pre-commit хуки
make virtual-lab-dry # Проверка матрицы виртуального стенда Docker/Podman
```

**Опциональные debug-only цели сравнения с эталонными утилитами** (не требуются для сборки, тестов, `pre-commit` и релизного `.deb`):

```bash
make check-debug-alternatives    # Статус установленных сторонних CLI-утилит
make install-debug-alternatives  # Установить опциональные утилиты сравнения
make compare-alternatives        # Сравнительная проверка под изолированным Xvfb
make compare-alternatives-live   # Только чтение: сравнение на текущем DISPLAY
```

---

## QA / CI Watchdog (автоматический контроль утечек)

Неинтерактивный Watchdog позволяет запускать `display-inspector` параллельно с автотестами GUI-приложения, пропускать прогрев (`--warmup-seconds`), выполнять пост-проверку после завершения процесса (`--post-exit-grace-secs`, по умолчанию `3` с), проверять пороги и сохранять историю + JUnit XML даже при падении или `SIGTERM`/`SIGINT`.

### Коды завершения (`Exit Codes`)

| Код | Вердикт | Описание |
|---|---|---|
| `0` | `PASS` | Утечек и превышений заданных порогов не обнаружено |
| `1` | `ERROR` | Системная ошибка, сбой подключения к X-серверу или ошибка записи отчёта |
| `2` | `ERROR` | Ошибка аргументов CLI, конфликт кандидатов `-a` или приложение не появилось за `--wait-for-app-secs` |
| `10` | `FAIL` | Обнаружена утечка (`SuspectedLeak` / `OrphanedLeak`) или нарушен порог |
| `124` | `TIMEOUT` | Истёк защитный таймаут `--max-wait-seconds` в режиме `--until-exit` |
| `130` | `INTERRUPTED` | Прервано по `SIGINT` / `SIGTERM` (отчёты `-o` / `--junit-xml` сохранены на диск) |

### Пример для GitHub Actions

```yaml
- name: Check X11 resource leaks
  run: |
    xvfb-run -a bash -c '
      ./my-gui-app --test-scenario &
      APP_PID=$!
      display-inspector -p "$APP_PID" \
        --wait-for-app-secs 10 \
        --warmup-seconds 2 \
        --until-exit \
        --max-wait-seconds 120 \
        --post-exit-grace-secs 3 \
        --fail-on-leak \
        --max-resource-growth Cursor=+2 \
        -o leak-report.json \
        --junit-xml leak-junit.xml
    '
```

### Пример для GitLab CI

```yaml
gui_leak_check:
  script:
    - |
      xvfb-run -a bash -c '
        ./my-gui-app --smoke &
        display-inspector -a my-gui-app \
          --wait-for-app-secs 10 \
          --until-exit \
          --fail-on-leak \
          --quiet \
          -o leak-report.json \
          --junit-xml leak-junit.xml
      '
  artifacts:
    when: always
    paths:
      - leak-report.json
    reports:
      junit: leak-junit.xml
```

---

## Troubleshooting

### Ubuntu 24.04 / 26.04 (Wayland и XWayland)

- **Список клиентов пуст или нет X11-сокета:** современные сессии GNOME запускают `XWayland` лениво (*on-demand*) только при старте первого X11-приложения. Запустите любое X11-приложение (или тестовый клиент) — после этого сокет в `/tmp/.X11-unix/` появится автоматически.
- **Автопоиск `XAUTHORITY` и ошибки доступа к `XWayland`:** `display-inspector` автоматически ищет куки в приоритетном порядке (строго в рамках прав текущего пользователя): `--xauthority` → `$XAUTHORITY` → `~/.Xauthority` → `/run/user/$UID/.mutter-Xwaylandauth.*` (GNOME Wayland в Ubuntu 24.04/26.04) → `/run/user/$UID/xauth_*` (KDE Plasma Wayland) → GDM / LightDM / Fly DM (Astra Linux) → переменные окружения собственных процессов того же UID (при работе по SSH). Содержимое байтов `MIT-MAGIC-COOKIE-1` никогда не выводится в логи или UI. При необходимости передайте путь явно через `--xauthority /path/to/Xauthority`.
- **Почему не видно нативных Wayland-приложений в X11-таблице:** `XRes` видит только клиентов `Xorg`/`XWayland`. Нативные Wayland-клиенты используют свой протокол и не разделяют пространство XID; для общей картины ОС и стека используйте `display-inspector --system-info`.

### Astra Linux 1.7 / 1.8 (PARSEC, ЗПС, VM)

- **Не видны процессы или их `PID`/имена (PARSEC / `hidepid=2`):** при включённом `hidepid=2` на `/proc` или при работе под более низким мандатным уровнем PARSEC ядро скрывает `/proc/<pid>` чужих или более привилегированных процессов. Запускайте `display-inspector` на соответствующем уровне целостности/секретности (либо учитывайте, что X11-клиент всё равно будет отображён по XID даже без доступа к `/proc`).
- **Запуск в режиме ЗПС (`astra-digsig-control`):** при включённой замкнутой программной среде бинарник и `.deb`-пакет должны быть подписаны доверенным корпоративным ключом вашей организации перед развёртыванием на целевых АРМ.
- **GUI в виртуальной машине без 3D-ускорения:** `--gui` автоматически переключается на программный рендеринг (`llvmpipe`). Убедитесь, что установлен пакет `libgl1-mesa-dri`; при отсутствии графических библиотек используйте TUI или `--once`.

### SSH, чужая сессия и `sudo`

- По умолчанию `sudo` сбрасывает `DISPLAY` и `XAUTHORITY`. Передавайте их явно или запускайте утилиту **без `sudo`** от имени владельца графической сессии:

```bash
DISPLAY=:0 XAUTHORITY="$HOME/.Xauthority" display-inspector
# либо при явном выборе дисплея:
display-inspector --display :0
```

- При работе по SSH без проброса X11 используйте CLI/TUI-режим (`display-inspector --once` или `--system-info`). При проблемах с псевдографикой добавьте `--ascii` и `--color never`.

### Лимиты Xorg (29-бит XID, `MaxClients`, `-maxclients` и прокси-ресурсы WM)

В протоколе X11 идентификатор ресурса (`XID`) имеет ширину **29 бит** (`0x1FFF_FFFF`, старшие 3 бита `29..=31` всегда равны `0`). Пространство делится на пулы клиентов по `resource_id_mask` из ответа `Setup`:

| `resource_id_mask` | Пул XID на клиента | Всего слотов (`total_client_slots`) | Доступно клиентам (`usable_client_slots`) |
|---|---|---|---|
| `0x007fffff` | `8 388 608` | `64` | `63` |
| `0x003fffff` | `4 194 304` | `128` | `127` |
| `0x001fffff` | `2 097 152` | `256` | `255` |
| `0x000fffff` | `1 048 576` | `512` | `511` |
| `0x0007ffff` | `524 288` | `1024` | `1023` |
| `0x0003ffff` | `262 144` | `2048` | `2047` |

- **Увеличение лимита клиентов в Xorg:** передайте флаг `-maxclients <64|128|256|512|1024|2048>` (например, в конфигурации дисплейного менеджера или через `Option "MaxClients"` в `xorg.conf.d`). Чем больше слотов, тем меньше XID-пул на одно приложение (выше риск `BadIDChoice` при утечке).
- **Уровни здоровья сервера (`Server Health & Limits`):** `HEALTHY` (`< 70%` слотов, нет сирот), `WARNING` (`70–89%` слотов, высокое давление на пул XID отдельного клиента или прокси-рост WM), `CRITICAL` (`>= 90%` слотов, наличие `OrphanedLeak` / осиротевших слотов или критическое заполнение пула XID).
- **Прокси-ресурсы композитора / оконного менеджера (WM):** при утечке окон или буферов приложением дополнительные `Pixmap`/`Picture` могут накапливаться на стороне самого WM (`fly-wm`, `mutter`, `gnome-shell`, `kwin_x11`, `xfwm4`, `marco`, `picom`). Инспектор отслеживает прирост `Pixmap`/`Picture` у WM и предупреждает о возможном прокси-росте.
- **Сырые параметры XID-пространства** (`resource_id_base`, `resource_id_mask`, `max_xids_per_client`, `total_client_slots`, `usable_client_slots`) доступны в debug-панели CLI/GUI и в шапке экспортируемых `.txt`-отчётов.

### Удалённые среды (SSH, RDP, VNC, VM) и коды ошибок

- **SSH без X11-форвардинга:** используйте `display-inspector --list-displays`, затем `display-inspector -D :0 --once` (или TUI). При `DISPLAY=localhost:10.0` (`ssh -X`/`-Y`) утилита предупредит, что проброшен локальный X-сервер клиента, и предложит переключиться на локальный дисплей хоста (`-D :0` / `-D :10`).
- **Терминалы с ограничениями:** корректная работа в non-TTY, конвейерах (`SIGPIPE`/`BrokenPipe`), `TERM=dumb`, `NO_COLOR=1`, `--ascii` и окнах `40×12`. При разрыве/перезапуске X-сервера `SessionController` сохраняет всю накопленную историю (до 10 000 записей) в статусе `DISCONNECTED` для анализа и экспорта.
- **0 / 1 / 2+ дисплеев и мониторы (RandR):** при 0 дисплеев выводится список проверенных путей (`/tmp/.X11-unix/`, `DISPLAY`, `WAYLAND_DISPLAY`); при 2+ дисплеях без `-D` в non-TTY возвращается код `2` и таблица кандидатов. Опрос мониторов выполняется строго через неблокирующий `RandR GetScreenResourcesCurrent` (без DDC/I2C EDID-фризов) и корректно деградирует при DPMS-сне или отсутствии `RandR` (в `Xvnc`/`xrdp`/VM).

| Код ошибки | Значение | Что проверить |
|---|---|---|
| `E_DISPLAY_CONNECT` | Ошибка подключения к дисплею | `DISPLAY`, сокеты `/tmp/.X11-unix/`, флаг `-D` |
| `E_AUTH` | Отказ авторизации X11 | `XAUTHORITY`, права файла, владелец сессии |
| `E_SERVER_TIMEOUT` | Таймаут ответа X-сервера | Зависание Xorg/GPU или медленный SSH/VPN |
| `E_MISSING_EXTENSION` | Отсутствует расширение (`XRes` и др.) | `xdpyinfo`, совместимость `Xvnc`/`xrdp`/XWayland |
| `E_IO` | Ошибка ввода-вывода / экспорта | Права на запись и свободное место на диске |
| `E_CONFIG` | Ошибка флагов или конфигурации | `display-inspector --help` |
| `E_UNEXPECTED_PROTOCOL` | Неожиданный ответ протокола X11 | Повторите с `--debug`, изучите `Debug Info` |
| `E_UNEXPECTED` | Непредвиденная внутренняя ошибка | Повторите с `--debug` и сохраните отчёт |

---

## Навигация по документации

- [Архитектурная документация (`docs/architecture/README.md`)](docs/architecture/README.md)
  - [Матрица ОС (`os-matrix.md`)](docs/architecture/os-matrix.md)
  - [Оконные серверы и протоколы (`window-servers-and-protocols.md`)](docs/architecture/window-servers-and-protocols.md)
  - [Выбор библиотек и альтернативы (`libraries-and-alternatives.md`)](docs/architecture/libraries-and-alternatives.md)
  - [Риски и упаковка (`risks-and-packaging.md`)](docs/architecture/risks-and-packaging.md)
  - [Виртуальный стенд Docker/Podman (`virtual-lab.md`)](docs/architecture/virtual-lab.md)
  - [Отчёт паритета с альтернативами (`alternatives-parity-report.md`)](docs/architecture/alternatives-parity-report.md)
- [План развития и задачи (`docs/plan/README.md`)](docs/plan/README.md)
