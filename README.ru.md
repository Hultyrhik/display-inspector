# display-inspector

[English](README.md) · **Русский**

Автономная утилита на Rust в едином бинарном файле (CLI, TUI и GUI) для инспекции клиентов Xorg/X11 и XWayland в Linux, диагностики стека Wayland и GPU, захвата визуальных элементов и обнаружения утечек серверных ресурсов как в реальном времени, так и после завершения процесса.

---

## Быстрый старт: установка и запуск

1. Откройте [страницу Releases на GitHub](https://github.com/Hultyrhik/display-inspector/releases).
2. Скопируйте ссылку на последний `.deb`-пакет (`display-inspector_<VERSION>_amd64.deb`).
3. Скачайте его в терминале:

   ```bash
   wget <вставьте-ссылку-на-deb>
   ```

4. Установите пакет:

   ```bash
   sudo apt install ./display-inspector_*.deb
   ```

   > По желанию: скачайте `SHA256SUMS` из того же релиза и проверьте файл командой `sha256sum -c SHA256SUMS --ignore-missing` перед установкой.

5. Запустите одним из основных способов:

   ```bash
   # 1. Интерактивный TUI (список клиентов и детектор утечек)
   display-inspector
   display-inspector -a firefox

   # 2. Графический интерфейс (единый бинарник; также есть ярлык в меню приложений)
   display-inspector --gui

   # 3. Разовый снимок CLI (удобно для SSH, пайпов и скриптов)
   display-inspector -a myapp --once
   display-inspector --leaks-only --once

   # 4. Безопасная самодиагностика окружения
   display-inspector doctor
   ```

   Проверка установки: `display-inspector --version` и `man display-inspector`.

---

## Быстрый старт: разработка

### Подготовка и первая сборка

```bash
# Установка toolchain Rust и сборочных зависимостей (или: make install-dependencies)
./scripts/bootstrap-dev.sh
source "$HOME/.cargo/env"   # если rustup был установлен впервые

make check-dependencies     # проверка системных пакетов и Cargo-утилит
make install-hooks          # подключение pre-commit хуков
make build                  # релизная сборка -> bin/display-inspector
```

### Полезные цели `make`

| Цель | Назначение |
| --- | --- |
| `make check` | Полная проверка: `fmt`, строгий `clippy`, тесты, ссылки/гигиена, `shellcheck`, сборка, smoke-тест |
| `make fmt` | Форматирование кода (`cargo fmt --all`) |
| `make lint` | Строгий `clippy` (с `--all-features` и headless `--no-default-features`) |
| `make test` | Запуск всех юнит- и интеграционных тестов workspace |
| `make build` / `make build-dev` | Сборка release или debug бинарника в `bin/display-inspector` |
| `make run-latest` | Запуск `./bin/display-inspector` |
| `make smoke` | Smoke-проверки скомпилированного `bin/display-inspector` |
| `make deb` | Сборка `.deb` (`-Zxz`, совместимость с Astra Linux 1.7) и проверка ABI/структуры |
| `make src-archive` | Архив исходников и обновление `dist/SHA256SUMS` |
| `make verify-abi` | Проверка `DT_NEEDED` и версий `GLIBC` у `bin/display-inspector` |
| `make next-version` | Показать следующую автоверсию (`0.1` → `0.2` → …) |
| `make local-matrix` | Локальная матрица проверок |
| `make virtual-lab-dry` | Проверка матрицы стенда Docker/Podman (`virtual-lab`, `virtual-lab-x11`, `virtual-lab-wayland`) |
| `make install-dependencies` | Установка apt-пакетов разработки, `rustup`, `cargo-zigbuild`, `cargo-deny` (Ubuntu/Debian) |
| `make check-dependencies` | Статус зависимостей разработки |

Для локальной сборки `.deb` с совместимостью под Astra Linux 1.7 (`glibc <= 2.28`, нужны `zig` и `cargo-zigbuild`):

```bash
make deb ARGS="--zigbuild --lintian"
```

<details>
<summary>Опциональные debug-only цели сравнения с эталонными утилитами (не нужны для сборки, тестов и релиза)</summary>

| Цель | Назначение |
| --- | --- |
| `make check-debug-alternatives` | Статус установленных сторонних CLI-утилит (`xrestop`, `xlsclients` и др.) |
| `make install-debug-alternatives` | Установка опциональных утилит сравнения (предпросмотр: `install-debug-alternatives-dry`) |
| `make compare-alternatives` | Сравнительная проверка под изолированным `Xvfb` |
| `make compare-alternatives-live` | Только чтение: сравнение на текущем `DISPLAY` / `WAYLAND_DISPLAY` |

</details>

---

## О проекте

**Содержание:** [Возможности](#возможности) · [Совместимость](#совместимость) · [Сценарии использования](#сценарии-использования) · [Режимы и клавиши TUI](#режимы-и-клавиши-tui) · [Архитектура](#архитектура) · [QA / CI Watchdog](#qa--ci-watchdog) · [CI/CD и упаковка](#cicd-и-упаковка) · [Troubleshooting](#troubleshooting) · [Документация](#документация)

### Возможности

- **Единый бинарник без жёстких GUI-зависимостей:** инспекция X11 работает через pure-Rust `x11rb` и `/proc` без линковки к `libX11.so`/`libxcb.so`. Режим `--gui` загружает графические библиотеки через `dlopen` с программным fallback (`llvmpipe`), поэтому CLI/TUI работает даже по минимальному SSH.
- **Детектор утечек в реальном времени и после выхода:**
  - *Live:* алгоритм «нижней полки» (rolling floor) ловит непрерывные и ступенчатые утечки `Cursor`, `Pixmap`, `GC`, `Window`, не реагируя на кэши рендера.
  - *Post-exit:* отслеживает `SetCloseDownMode(RetainPermanent/RetainTemporary)`, унаследованные X11-сокеты без `FD_CLOEXEC`, состояния `Zombie`/`D` и удержание ссылок WM/композитором.
- **История, опорные точки и экспорт:** кольцевой буфер до **10 000 записей** (< 5 МиБ RAM), новейшие сверху, таймстампы `YYYY-MM-DD HH:MM:SS`, скрытие/очистка неизменившихся снимков, сравнение с baseline и атомарный экспорт в `.txt`, `.json`, `.csv`, `.md` или санитизированный пакет диагностики `.tar.gz` (`--anonymize`).
- **Трассировка X11 `RECORD` и визуальный инспектор:** опциональная живая лента `Create*`/`Free*` по конкретным XID (`--trace-xid`) и захват окон, пиксмапов и активного курсора 1:1 в RGBA/PNG (`--inspect-visual`).
- **Самодиагностика и два языка UI:** встроенная команда `display-inspector doctor`, генератор утечек `demo-leak` и переключение языка `EN` ↔ `RU` на лету (клавиша `L` в TUI; по умолчанию по локали).
- **Безопасность по умолчанию:** работа без `root`, защита от переиспользования PID по `(pid, starttime)`, маркировка своих соединений `[self]`, таймауты сокетов X11 и маскировка секретов/куки при экспорте.

### Совместимость

| ОС | `glibc` | Окружение / особенности | Оконные серверы | Статус |
| --- | --- | --- | --- | --- |
| **Astra Linux 1.7** | 2.28 | Fly, PARSEC / ЗПС, `dpkg` 1.19 (`-Zxz`) | Xorg / X11 | Поддерживается (`.deb` `amd64`) |
| **Astra Linux 1.8** | 2.36 | Fly, PARSEC / ЗПС | Xorg / X11, XWayland | Поддерживается (`.deb` `amd64`) |
| **Ubuntu 24.04 LTS** | 2.39 | GNOME / Wayland | XWayland, Xorg / X11, диагностика Wayland | Поддерживается (`.deb` `amd64`) |
| **Ubuntu 26.04 LTS** | ≥ 2.39 | GNOME / Wayland (XWayland on-demand) | XWayland, Xorg / X11, диагностика Wayland | Поддерживается (`.deb` `amd64`) |

Готовый `.deb` собирается для `amd64`. Из исходников код также переносится и собирается на `arm64` (в т.ч. Байкал-М) и `e2k` (Эльбрус).

### Сценарии использования

```bash
# Разрешение конфликтов при нескольких одноимённых клиентах
display-inspector -a firefox --pid 12345
display-inspector -a firefox --id 0x00400000

# Разовый снимок с расширенной отладочной информацией
display-inspector -a myapp --once --debug

# Экспорт истории (txt, json, csv, md) или пакета диагностики для баг-репорта
display-inspector -a demo --pid 12345 -o report.txt
display-inspector -a demo -o report.json --anonymize
display-inspector -a demo --export-bundle diag.tar.gz --anonymize

# Сохранение опорного снимка (baseline) и сравнение
display-inspector -a myapp --save-baseline before.json
display-inspector -a myapp --diff-baseline before.json

# Живая трассировка X11 RECORD (Create*/Free* по XID)
display-inspector -a myapp --trace-xid

# Профиль ОС, графического стека, пайплайна вывода и источников данных
display-inspector --system-info --debug

# Список дисплеев без пробуждения спящего XWayland и явное подключение
display-inspector --list-displays
display-inspector --display :0 --xauthority /run/user/$(id -u)/.mutter-Xwaylandauth.XXXXXX

# Проба дисплея и дамп визуальных элементов (1:1 PNG)
display-inspector --probe-display --display :99
display-inspector -a demo --inspect-visual --dump-visual ./visual-dump

# Генерация автодополнений shell (bash, zsh, fish)
display-inspector completions bash
```

**Самопроверка детектора утечек (`demo-leak`):**

```bash
# Терминал 1: утечка 30 курсоров по 5 шт/с с удержанием 5 с
display-inspector demo-leak --resource cursor --count 30 --rate 5 --hold-seconds 5

# Терминал 2: наблюдение за утечкой в реальном времени
display-inspector -a demo-leak --debug
```

Полезные флаги `demo-leak` (`display-inspector demo-leak --help`): `--resource <cursor|pixmap|gc|window|mixed>`, `--pixmap-size 64x64`, `--staircase-interval-secs <S>`, `--retain-after-exit`, `--inherit-fd-seconds <S>`, `--cleanup` (эталонный клиент без утечки), `--cleanup-xid <XID>`.

### Режимы и клавиши TUI

| Режим | Обновление | История |
| --- | --- | --- |
| **Список клиентов (`AppList`)** | Опциональное автообновление (по умолчанию **2 с**, пауза `p`/`Space`) или вручную (`r`/`F5`) | Текущий снимок |
| **Наблюдение (`AppWatch`)** | Монотонное автообновление **1 с** (пауза `p`/`Space`) или вручную (`r`/`F5`) | До **10 000** записей, новейшие сверху (`YYYY-MM-DD HH:MM:SS`) |

| Контекст | Клавиша | Действие |
| --- | --- | --- |
| Глобально | `q` / `Ctrl+C` | Выход (с восстановлением терминала) |
| Глобально | `d` | Показать / скрыть отладочную панель (`Debug Info` и тайминги) |
| Глобально | `D` | Селектор дисплеев и переключение на лету |
| Глобально | `L` | Переключить язык интерфейса (`EN` ↔ `RU`) |
| Глобально | `b` / `B` / `f` | Задать baseline / сбросить baseline / фильтр изменённых строк (`Δ ≠ 0`) |
| Глобально | `?` | Открыть / закрыть справку |
| `AppList` | `r` / `F5` | Обновить список клиентов сейчас |
| `AppList` | `p` / `Space` | Пауза / возобновление автообновления списка (2 с) |
| `AppList` | `↑`/`↓` (`k`/`j`), `PgUp`/`PgDn`, `Home`/`End` | Навигация по таблице |
| `AppList` | `/` | Поиск по имени, `WM_CLASS` или заголовку |
| `AppList` | `l` | Фильтр «только утечки / осиротевшие» (исключает `[self]`) |
| `AppList` | `s` / `S` | Сменить колонку сортировки / направление |
| `AppList` | `Enter` | Открыть приложение в режиме `AppWatch` |
| `AppWatch` | `Esc` / `Backspace` | Вернуться в `AppList` |
| `AppWatch` | `p` / `Space` | Пауза / возобновление опроса (1 с) |
| `AppWatch` | `r` / `F5` | Внеочередной опрос прямо сейчас |
| `AppWatch` | `t` / `u` | Вкл./выкл. трассировку X11 `RECORD` / только неосвобождённые XID |
| `AppWatch` | `c` | Скрыть / показать неизменившиеся снимки |
| `AppWatch` | `X` | Удалить неизменившиеся снимки (с подтверждением) |
| `AppWatch` | `w` / `e` | Экспортировать историю (`txt`/`json`/`csv`/`md`) |

Поддержка legacy-терминалов: `--color <auto|always|never>`, `--ascii` и `NO_COLOR`.

### Архитектура

```mermaid
flowchart TD
    subgraph OS["Окружение Linux (Xorg / XWayland / Wayland / /proc)"]
        X11["X11-сокет / XRes v1.2 / XComposite / XFixes / RECORD"]
        PROC["/proc/<pid> (stat, cmdline, fd, status)"]
    end

    subgraph Core["crates/core (display-inspector-core, без UI-зависимостей)"]
        BE["X11Backend (pure-Rust x11rb, таймауты, AtomCache)"]
        LEAK["LeakDetector (rolling floor + 4 post-exit сценария)"]
        REC["RecordSession (трассировка Create*/Free* XID)"]
        SYS["SystemDisplayProfile и doctor"]
        VIS["VisualCapture (1:1 RGBA + встроенный PNG)"]
        SESS["SessionController & HistoryBuffer (10 000, < 5 МиБ)"]
        EXP["Export (txt/json/csv/md, .tar.gz bundle, baseline)"]
    end

    subgraph Front["Единый бинарник src/ (display-inspector)"]
        CLI["cli / TUI (clap, ratatui, watchdog, completions, manpage)"]
        GUI["gui (eframe/egui + glow, dlopen + software fallback)"]
    end

    X11 --> BE
    X11 --> REC
    PROC --> BE
    PROC --> SYS
    X11 --> VIS
    BE --> LEAK
    LEAK --> SESS
    REC --> CLI
    REC --> GUI
    SESS --> EXP
    SESS --> CLI
    SESS --> GUI
    SYS --> CLI
    SYS --> GUI
    VIS --> CLI
    VIS --> GUI
```

- **`crates/core`:** UI-независимое ядро (`unsafe_code = deny`, без `unwrap()`/`expect()`). Включает pure-Rust `x11rb` (`XRes` v1.2/v1.0), контроль `(pid, starttime)`, маркировку `[self]`, детектор утечек, трассировщик `RECORD`, `doctor`, захват визуальных элементов + PNG без внешних зависимостей, `SessionController`/`HistoryBuffer`, baseline diff, экспортёры и тестовые фикстуры.
- **`src/cli`:** `clap` CLI, `ratatui` TUI с `TerminalGuard`, неинтерактивный QA/CI Watchdog, генерация completions и man-страницы (`--generate-manpage`).
- **`src/gui`:** интерфейс `eframe`/`egui` + `glow` с `dlopen` (0 жёстких GUI-зависимостей в `DT_NEEDED`) и software fallback, встроенным кириллическим шрифтом `DejaVuSansMono.ttf`, верхними вкладками (*Приложения*, *Система и дисплей*), подвкладками наблюдения (*Обзор*, *Визуальные элементы*, *RECORD Lifecycle*), виртуализацией 10 000 строк и графиками с min/max-даунсэмплингом.

### QA / CI Watchdog

Запускайте `display-inspector` параллельно с GUI-автотестами: пропуск прогрева (`--warmup-seconds`), ожидание выхода (`--until-exit`), пост-проверка (`--post-exit-grace-secs`, по умолчанию `3`), проверка порогов и гарантированная запись отчёта/JUnit XML даже при `SIGTERM`/`SIGINT`.

| Код | Вердикт | Значение |
| --- | --- | --- |
| `0` | `PASS` | Утечек и превышений порогов нет |
| `1` | `ERROR` | Системная ошибка, сбой подключения к X11 или записи отчёта |
| `2` | `ERROR` | Ошибка аргументов CLI, конфликт `-a` или приложение не появилось за `--wait-for-app-secs` |
| `10` | `FAIL` | Обнаружена утечка (`SuspectedLeak` / `OrphanedLeak`) или превышен порог |
| `124` | `TIMEOUT` | Истёк `--max-wait-seconds` в режиме `--until-exit` |
| `130` | `INTERRUPTED` | Прервано по `SIGINT`/`SIGTERM` (отчёты сохранены) |

<details>
<summary>Примеры для GitHub Actions и GitLab CI</summary>

**GitHub Actions**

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

**GitLab CI**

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

</details>

### CI/CD и упаковка

- Каждый `push` в `main` (без `[skip release]`) запускает [`.github/workflows/release.yml`](.github/workflows/release.yml) (также доступен ручной запуск).
- [`scripts/next-version.sh`](scripts/next-version.sh) автоматически увеличивает минорную версию (`0.1` → `0.2` → … → `0.10`).
- Сборка выполняется через `cargo-zigbuild` (`glibc <= 2.28` для Astra Linux 1.7), упаковка — через `dpkg-deb --root-owner-group -Zxz` (без `zstd`, для `dpkg` 1.19).
- Проверки [`scripts/verify-binary-abi.sh`](scripts/verify-binary-abi.sh) и матрица установки в `debian:10`, `debian:12`, `ubuntu:24.04`, `ubuntu:rolling` защищают каждый релиз.
- Публикация атомарна: draft → загрузка `.deb`, `-src.tar.gz`, `SHA256SUMS` → проверка → publish.

### Troubleshooting

- **Ubuntu 24.04 / 26.04 (Wayland / XWayland):** GNOME запускает `XWayland` лениво при старте первого X11-приложения. `XAUTHORITY` ищется автоматически в рамках прав текущего пользователя (`--xauthority` → `$XAUTHORITY` → `~/.Xauthority` → `/run/user/$UID/.mutter-Xwaylandauth.*` → `xauth_*` → пути DM → окружение собственных процессов). Байты куки никогда не логируются. Нативные Wayland-клиенты не видны в `XRes`; для них используйте `--system-info` и `doctor`.
- **Astra Linux 1.7 / 1.8 (PARSEC, ЗПС, VM):** при `hidepid=2` или низком мандатном уровне чужие `/proc/<pid>` скрыты (клиенты X11 всё равно отображаются по XID). В режиме ЗПС подпишите бинарник/`.deb` доверенным ключом. VM без 3D-ускорения используют `llvmpipe` (пакет `libgl1-mesa-dri`); при отсутствии GUI-библиотек используйте TUI или `--once`.
- **SSH / `sudo` / ограниченный TTY:** запускайте от имени владельца графической сессии (без `sudo`) или явно передавайте `DISPLAY`/`XAUTHORITY`: `display-inspector --display :0`. По SSH без проброса X11 используйте `--list-displays`, `--once`, `--ascii` и `--color never`. При обрыве X-сервера история сохраняется в статусе `DISCONNECTED`.

<details>
<summary>Лимиты Xorg (29-бит XID и <code>MaxClients</code>)</summary>

В X11 идентификатор ресурса (`XID`) занимает 29 бит (`0x1FFF_FFFF`). Маска `resource_id_mask` делит его на слоты клиентов:

| `resource_id_mask` | Пул XID на клиента | Всего слотов | Доступно клиентам |
| --- | --- | --- | --- |
| `0x007fffff` | `8 388 608` | `64` | `63` |
| `0x003fffff` | `4 194 304` | `128` | `127` |
| `0x001fffff` | `2 097 152` | `256` | `255` |
| `0x000fffff` | `1 048 576` | `512` | `511` |
| `0x0007ffff` | `524 288` | `1024` | `1023` |
| `0x0003ffff` | `262 144` | `2048` | `2047` |

Лимит клиентов Xorg повышается флагом `-maxclients <64..2048>` (или `Option "MaxClients"` в `xorg.conf.d`), но уменьшает пул XID на клиента. Инспектор также отслеживает прокси-ресурсы WM (`Pixmap`/`Picture`) и оценивает здоровье сервера как `HEALTHY` (< 70%), `WARNING` (70–89% или давление на пул XID/WM) и `CRITICAL` (≥ 90% или осиротевшие слоты).

</details>

<details>
<summary>Коды ошибок</summary>

| Код | Значение | Что проверить |
| --- | --- | --- |
| `E_DISPLAY_CONNECT` | Ошибка подключения к дисплею | `DISPLAY`, `/tmp/.X11-unix/`, `-D` |
| `E_AUTH` | Отказ авторизации X11 | `XAUTHORITY`, права файла, владелец сессии |
| `E_SERVER_TIMEOUT` | Таймаут ответа X-сервера | Зависание Xorg/GPU или медленный SSH/VPN |
| `E_MISSING_EXTENSION` | Нет расширения (`XRes` и др.) | `xdpyinfo`, совместимость `Xvnc`/`xrdp`/XWayland |
| `E_IO` | Ошибка ввода-вывода / экспорта | Права на запись и место на диске |
| `E_CONFIG` | Ошибка флагов или конфигурации | `display-inspector --help` |
| `E_UNEXPECTED_PROTOCOL` | Неожиданный ответ протокола X11 | Повторите с `--debug`, изучите `Debug Info` |
| `E_UNEXPECTED` | Внутренняя ошибка | Повторите с `--debug` и сохраните пакет диагностики |

</details>

### Документация

- [Архитектура (`docs/architecture/README.md`)](docs/architecture/README.md)
  - [Матрица ОС (`os-matrix.md`)](docs/architecture/os-matrix.md)
  - [Оконные серверы и протоколы (`window-servers-and-protocols.md`)](docs/architecture/window-servers-and-protocols.md)
  - [Выбор библиотек и альтернативы (`libraries-and-alternatives.md`)](docs/architecture/libraries-and-alternatives.md)
  - [Риски и упаковка (`risks-and-packaging.md`)](docs/architecture/risks-and-packaging.md)
  - [Виртуальный стенд Docker/Podman (`virtual-lab.md`)](docs/architecture/virtual-lab.md)
  - [Отчёт паритета с альтернативами (`alternatives-parity-report.md`)](docs/architecture/alternatives-parity-report.md)
- [План развития и задачи (`docs/plan/README.md`)](docs/plan/README.md)

### Лицензия

[MIT](LICENSE)
