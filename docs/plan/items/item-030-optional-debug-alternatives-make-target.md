# Задача 030: [Инфраструктура / Debug-only] Опциональные `Makefile`-цели для установки и проверки альтернатив сравнения

- **Приоритет:** Наивысший
- **Статус:** Finished
- **Зависимости:** `003`, `004`, `024`, `026`

## Цель
Предоставить разработчикам и QA простую, безопасную и полностью **опциональную (strictly debug-only)** установку и проверку эталонных утилит Linux, с которыми сравнивается `display-inspector` в задаче `031` — **не затрагивая** обязательные зависимости сборки (`make install-dependencies`), обязательный гейт `make check-dependencies`, `pre-commit` и состав релизного `.deb`-пакета (задача `008`).

## Предварительное исследование (проверено в репозитории и на Ubuntu 26.04)
- В текущем `Makefile` уже есть `install-dependencies` и `check-dependencies` (передающие `APT_PACKAGES` и `CARGO_TOOLS` в `scripts/check-dependencies.sh`). Альтернативные утилиты туда **добавлять нельзя** — иначе они станут обязательными на headless-серверах и Astra Linux 1.7.
- На хосте Ubuntu 26.04.1 LTS уже установлены базовые пакеты `x11-utils` (`xdpyinfo`, `xlsclients`, `xlsatoms`, `xwininfo`, `xprop`, `xkill`), `x11-xserver-utils` (`xrandr`, `xset`, `xauth` и др.) и `lsof`.
- Доступны в `apt` (на Ubuntu 26.04), но не установлены:
  - `xrestop` (`0.6-2`, universe) — эталон `XRes` счётчиков и байтов пиксмапов;
  - `mesa-utils` (`9.0.0-2build1`, universe) — `glxinfo`, `eglinfo`;
  - `libdrm-tests` (`2.4.134`, universe) — `modetest` (DRM/KMS коннекторы, режимы, DPMS);
  - `drm-info` (`2.6.0-2ubuntu2`, universe) — JSON/дерево возможностей DRM/KMS и драйверов;
  - `wayland-utils` (`1.3.0-1`, universe) — `wayland-info` (протоколы и output Wayland-композитора);
  - `xtrace` (`1.4.0-1build1`, universe) — трассировка X11-протокола (`Create*`/`Free*`);
  - `wmctrl` (`1.07+...`, universe) и `xdotool` (universe) — вспомогательная проверка окон и классов;
  - `vulkan-tools` (universe) — `vulkaninfo` (дополнительная сверка GPU/ICD при наличии).
- **Нюанс совместимости ОС:** на `Debian 10` / **Astra Linux 1.7** часть пакетов (`drm-info`, `wayland-utils`, `libdrm-tests` старых версий) может отсутствовать в стандартных репозиториях, поэтому установщик обязан проверять наличие кандидата через `apt-cache show` для каждого пакета отдельно и **не падать**, если опциональный пакет недоступен в текущей ОС!

## Требования

### 1. Единый источник правды (DRY / KISS): `scripts/debug-alternatives.sh`
Создать переиспользуемый shell-скрипт `scripts/debug-alternatives.sh` с подкомандами `--list`, `--check` (по умолчанию), `--check --strict` и `--install` (`--dry-run` поддерживается для безопасной проверки в тестах и CI):
- **Реестр инструментов** в одном массиве (без дублирования между `Makefile`, `check-dependencies.sh` и `compare-alternatives.sh` из `031`):
  - **Базовая группа (`core-debug` — обычно доступна на Debian 10/12 и Ubuntu 24/26):**
    `xrestop`, `x11-utils`, `x11-xserver-utils`, `lsof`, `mesa-utils`;
  - **Расширенная группа (`extra-debug` — опционально, может отсутствовать на старых ОС/без `universe`):**
    `libdrm-tests`, `drm-info`, `wayland-utils`, `xtrace`, `wmctrl`, `xdotool`, `vulkan-tools`.
- **Информативный UI/UX-вывод `--check`:**
  - таблица с колонками: `GROUP`, `PACKAGE`, `BINARIES`, `STATUS` (`OK` / `MISSING` / `UNAVAILABLE`), `VERSION`, `COMPARES WITH`;
  - для каждой записи понятно написано, **какую именно область `display-inspector` она перепроверяет** (например, `xrestop` → `XRes counts & pixmap_bytes`; `xwininfo`/`xprop` → `window tree, geometry, WM_CLASS/_NET_WM_PID`; `xrandr`/`modetest` → `monitors, preferred mode, DPMS`);
  - внизу сводка: `Installed: X | Missing: Y | Unavailable in repo: Z` и подсказка `make install-debug-alternatives` (без паники и с exit `0`, если не указан `--strict`).
- **Безопасный `--install`:**
  - поддерживает `--dry-run` (печатает точный план `apt-get` без `sudo` и изменений в системе);
  - поддерживает выбор группы (`--group core` / `--group all`, по умолчанию `all` с авто-пропуском отсутствующих в репозитории пакетов);
  - проверяет доступность `apt-get` / `apt-cache` (при работе на не-Debian ОС выдаёт понятное сообщение и завершается чисто);
  - использует `SUDO` только когда `id -u != 0`, запускает `apt-get update` и устанавливает **только реально доступные и ещё не установленные** пакеты, затем автоматически печатает итоговую таблицу `--check`.
- **Строгая поддержка `NO_COLOR` / `--ascii`**, защита от пустых строк и понятные коды возврата.

### 2. Опциональные цели в `Makefile` (Debug-Only)
Добавить в `Makefile` (и в `.PHONY`):
- **`install-debug-alternatives`** — вызывает `./scripts/debug-alternatives.sh --install` (с понятным комментарием `# Optional debug-only target: installs reference CLI tools for output comparison; NOT required for build or .deb`);
- **`check-debug-alternatives`** — вызывает `./scripts/debug-alternatives.sh --check` (read-only, exit `0` даже если часть инструментов отсутствует, чтобы никогда не ломать сборку/CI);
- **`install-debug-alternatives-dry`** (или поддержка `ARGS=--dry-run`) — безопасный предпросмотр устанавливаемых пакетов;
- Не изменять `APT_PACKAGES` в `install-dependencies` и не добавлять эти пакеты в `install-hooks` / `pre-commit` / `build`!

### 3. Ненавязчивая интеграция в `scripts/check-dependencies.sh` и документацию
- В `scripts/check-dependencies.sh` добавить компактный необязательный раздел `Optional Debug Alternatives (comparison only)` (вызывает `./scripts/debug-alternatives.sh --check` или сообщает краткую строку `OK/missing`), выводя статусы строго как `[INFO]` / `[OPT]`, **никогда не увеличивая `FAIL_COUNT`**.
- Обновить комментарий в `Makefile` и краткий блок в `docs/architecture/libraries-and-alternatives.md` о том, что альтернативные инструменты ставятся исключительно опциональной debug-целью.

## Тестирование и критерии приёмки
- [x] `./scripts/debug-alternatives.sh --check` и `make check-debug-alternatives` отрабатывают без ошибок (exit `0`), корректно различают уже установленные (`x11-utils`, `x11-xserver-utils`, `lsof`) и отсутствующие пакеты.
- [x] `./scripts/debug-alternatives.sh --install --dry-run` корректно формирует план установки без запуска `sudo` и безопасно пропускает недоступные в `apt` пакеты.
- [x] `make check-dependencies` по-прежнему НЕ падает из-за отсутствия optional debug-пакетов (и `APT_PACKAGES` / `.deb`-спецификация `008` остаются чистыми).
- [x] Пройдена проверка `shellcheck scripts/debug-alternatives.sh` и `./scripts/check.sh`.
- [x] Поддерживается `NO_COLOR` / `--ascii`, вывод читаем и содержит все полезные метаданные (версии, бинарники, область сравнения).

## Результаты выполнения и верификации
- Создан единый скрипт-реестр [`scripts/debug-alternatives.sh`](../../../scripts/debug-alternatives.sh) (`--list`, `--check`, `--check --strict`, `--install`, `--dry-run`, `--group core|all`, `--ascii`, `NO_COLOR`).
- В [`Makefile`](../../../Makefile) добавлены debug-only цели `install-debug-alternatives`, `install-debug-alternatives-dry` и `check-debug-alternatives`; обязательный список `APT_PACKAGES` и `pre-commit` не изменялись.
- В [`scripts/check-dependencies.sh`](../../../scripts/check-dependencies.sh) добавлен необязательный раздел `Optional Debug Alternatives (comparison only)` со статусами `[OPT]`/`[INFO]` (не влияет на `FAIL_COUNT`).
- Обновлён [`docs/architecture/libraries-and-alternatives.md`](../../architecture/libraries-and-alternatives.md) с пометкой о строго опциональной debug-only установке альтернатив.
- Проверки:
  - `./scripts/debug-alternatives.sh --check` / `make check-debug-alternatives`: exit `0` (`Installed: 3 | Missing: 9 | Unavailable in repo: 0` — `x11-utils`, `x11-xserver-utils`, `lsof`).
  - `./scripts/debug-alternatives.sh --install --dry-run` и `--group core` / `make install-debug-alternatives-dry`: exit `0`, план формируется без `sudo`.
  - `./scripts/debug-alternatives.sh --check --strict`: exit `1` при наличии отсутствующих пакетов.
  - `make check-dependencies`: exit `0` (`OK: 57 | WARN: 7 | FAIL: 0`).
  - `shellcheck` и полный `./scripts/check.sh` (8/8 шагов): PASS.
