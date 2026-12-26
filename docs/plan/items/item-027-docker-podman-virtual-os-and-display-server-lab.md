# Задача 027: [Виртуальный стенд / Docker & Podman] Локальный запуск виртуальных ОС (Astra 1.7/1.8 ABI, Ubuntu 24/26) и оконных серверов (Xorg dummy, Xvfb, Xvnc, Headless Wayland + XWayland)

- **Приоритет:** Наивысший
- **Статус:** Finished
- **Зависимости:** `003`, `004`, `023`, `024`, `026`

## Цель
Дать разработчику и QA простой, воспроизводимый способ **локально запускать недостающие ОС и оконные серверы в виртуальном пространстве (Docker / Podman без `--privileged`)** для проверки `display-inspector` на всём парке целевых конфигураций:
- **Недостающие целевые ОС:** `debian:10` (ABI-эквивалент **Astra Linux 1.7**, `glibc 2.28`, `dpkg 1.19` без `zstd`), `debian:12` (ABI-эквивалент **Astra Linux 1.8**, `glibc 2.36`), `ubuntu:24.04` (**Ubuntu 24.04 LTS**), `ubuntu:26.04` (**Ubuntu 26.04 LTS**);
- **Виртуальные оконные серверы без физического монитора и GPU:**
  1. `headless` (`0` дисплеев, чистая SSH/серверная среда);
  2. `xvfb` (`Xvfb` — виртуальный X11-фреймбуфер с `XRes` v1.2, `RENDER`, `SHM`, `RECORD`, `RandR`, `Composite`);
  3. `xorg-dummy` (настоящий сервер `Xorg` с драйвером `xf86-video-dummy` и виртуальной мульти-мониторной конфигурацией `xorg-dummy.conf`!);
  4. `xvnc` (`TigerVNC` / `Xvnc` — удалённый X11-сервер с урезанным набором расширений);
  5. `wayland-weston` (`weston --backend=headless-backend.so --use-pixman --xwayland` — настоящий headless Wayland-композитор + `XWayland` полностью в софтварном режиме, без GPU!).

## Требования

### 1. Чистая DRY-структура виртуального стенда (`tests/virtual-lab/`)
- Создать компактные, легко читаемые конфигурации без дублирования логики (один общий раннер `entrypoint-matrix.sh` на все контейнеры!):
  - `tests/virtual-lab/xorg-dummy.conf` — валидная конфигурация настоящего `Xorg` на базе `Driver "dummy"` (1280×720 виртуальный экран, `IgnoreABI`, без обращения к `/dev/tty*` и физическому DRM);
  - `tests/virtual-lab/entrypoint-matrix.sh` — единый скрипт запуска внутри любого контейнера, который по параметру `VIRTUAL_SERVERS` последовательно поднимает запрошенные виртуальные серверы (`headless`, `xvfb`, `xorg-dummy`, `xvnc`, `wayland-weston`), прогоняет `display-inspector --system-info --debug`, `--probe-display` и валидные/утекающие/невалидные тестовые приложения из задачи `026`, собирает отладочные логи и печатает единую таблицу результатов;
  - `tests/virtual-lab/Dockerfile.debian10` — база `debian:10` (archive.debian.org, `glibc 2.28`, `Xvfb`, `Xorg` + `xserver-xorg-video-dummy`, `xauth`, `tigervnc-standalone-server` при наличии);
  - `tests/virtual-lab/Dockerfile.debian12` — база `debian:12` (`glibc 2.36`, `Xvfb`, `Xorg` + `dummy`, `weston` + `xwayland`, `tigervnc-standalone-server`, `xauth`);
  - `tests/virtual-lab/Dockerfile.ubuntu24` — база `ubuntu:24.04` (`Xvfb`, `Xorg` + `dummy`, `weston` + `xwayland`, `tigervnc-standalone-server`, `xauth`);
  - `tests/virtual-lab/Dockerfile.ubuntu26` — база `ubuntu:26.04` (`Xvfb`, `Xorg` + `dummy`, `weston` + `xwayland`, `tigervnc-standalone-server`, `xauth`).

### 2. Удобный единый скрипт-оркестратор (`scripts/virtual-lab.sh`) и цели `Makefile`
- Скрипт `scripts/virtual-lab.sh` (KISS & UX-friendly):
  - автоматически выбирает доступный контейнерный движок (`docker` или rootless `podman`, с возможностью переопределить через `--engine docker|podman`);
  - поддерживает гибкую фильтрацию матрицы:
    - `--os <debian10|debian12|ubuntu24|ubuntu26|all>` (по умолчанию `all`);
    - `--server <headless|xvfb|xorg-dummy|xvnc|wayland-weston|all>` (по умолчанию `all`);
    - `--binary <PATH>` (по умолчанию `bin/display-inspector`, при необходимости собирает свежий бинарник);
    - `--dry-run` — проверяет валидность всех `Dockerfile.*`, `xorg-dummy.conf`, `entrypoint-matrix.sh`, наличие движка, и печатает точную таблицу матрицы и команды запуска (работает оффлайн без запущенного Docker-демона!);
    - `--keep-logs <DIR>` — сохраняет полные отладочные логи каждого контейнера и каждого оконного сервера для разбора сбоев;
    - `--debug` — подробный вывод команд и диагностической информации;
  - запускает контейнеры **без `--privileged`** (безопасный unprivileged запуск, `XDG_RUNTIME_DIR=/tmp/runtime-lab`, софтварный `pixman` для Weston и `dummy` для Xorg);
  - при недоступности демона Docker/Podman печатает понятный 3-блочный диагноз (что не так / вероятная причина / точная команда запуска службы или `podman` fallback) и никогда не оставляет висящих контейнеров (очистка через `trap`).
- Добавить цели в `Makefile`:
  - `make virtual-lab` — запуск полной матрицы ОС × оконных серверов;
  - `make virtual-lab-dry` — оффлайн-проверка конфигурации стенда и вывод плана матрицы;
  - `make virtual-lab-x11` — быстрый прогон X11-серверов (`xvfb`, `xorg-dummy`, `xvnc`);
  - `make virtual-lab-wayland` — быстрый прогон headless Wayland + XWayland (`wayland-weston`).

### 3. Интеграция проверки целостности стенда в `pre-commit` и документация
- Добавить в `scripts/check.sh` автоматическую быструю проверку валидности виртуального стенда:
  - `shellcheck` для `scripts/virtual-lab.sh` и `tests/virtual-lab/entrypoint-matrix.sh`;
  - `./scripts/virtual-lab.sh --dry-run` (подтверждает, что все `Dockerfile.*`, `xorg-dummy.conf` и матрица ОС/серверов синтаксически корректны и согласованы);
  - при наличии `tests/virtual-lab/xorg-dummy.conf` — базовая структурная проверка секций `Device`/`Monitor`/`Screen`.
- Создать краткое и практичное руководство `docs/architecture/virtual-lab.md` с объяснением:
  - как запускаются виртуальный `Xorg` (`Xvfb`, `Xorg + dummy`, `Xvnc`) и headless `Wayland` (`weston --backend=headless-backend.so --use-pixman --xwayland`, `wlroots` `WLR_BACKENDS=headless`) внутри Docker/Podman;
  - таблица поддерживаемых комбинаций «ОС × Оконный сервер × Что проверяется»;
  - готовые однострочные команды запуска для разработчика.

## Тестирование и критерии приёмки
- [x] Созданы `tests/virtual-lab/{Dockerfile.debian10,Dockerfile.debian12,Dockerfile.ubuntu24,Dockerfile.ubuntu26,xorg-dummy.conf,entrypoint-matrix.sh}`, `scripts/virtual-lab.sh` и `docs/architecture/virtual-lab.md`.
- [x] `./scripts/virtual-lab.sh --dry-run` и `make virtual-lab-dry` выполняются успешно и без сети/демона выводят полную валидированную матрицу ОС × оконных серверов.
- [x] Все скрипты (`scripts/virtual-lab.sh`, `tests/virtual-lab/entrypoint-matrix.sh`) проходят `shellcheck` без предупреждений.
- [x] Проверка целостности виртуального стенда интегрирована в `scripts/check.sh` (`pre-commit`).
- [x] `./scripts/check.sh` и `pre-commit run --all-files` проходят на 100%.

## Итоги реализации и заметки
- **Контейнерная база (`tests/virtual-lab/`):** добавлены 4 целевых `Dockerfile.*` (`debian10` ≈ Astra 1.7 `glibc 2.28`, `debian12` ≈ Astra 1.8 `glibc 2.36`, `ubuntu24`, `ubuntu26`), единая конфигурация виртуального Xorg `xorg-dummy.conf` (`Driver "dummy"`, `DontVTSwitch`, 1280×720) и общий раннер `entrypoint-matrix.sh` для `headless`, `xvfb`, `xorg-dummy`, `xvnc` и `wayland-weston` (`weston --backend=headless-backend.so --use-pixman --xwayland`).
- **Оркестратор и `Makefile` (`scripts/virtual-lab.sh`):** автовыбор `docker` / rootless `podman`, фильтры `--os`/`--server`/`--binary`/`--keep-logs`/`--dry-run`/`--debug`, unprivileged запуск, 3-блочная диагностика при недоступном демоне, цели `virtual-lab`, `virtual-lab-dry`, `virtual-lab-x11`, `virtual-lab-wayland`.
- **Документация и pre-commit:** добавлен [virtual-lab.md](../../architecture/virtual-lab.md), а `scripts/check.sh` теперь автоматически прогоняет `shellcheck` и `./scripts/virtual-lab.sh --dry-run` на каждом коммите.
