# План развития `display-inspector`

## О проекте

**`display-inspector`** — промышленная (production-ready) утилита на языке **Rust** (CLI + TUI + GUI в **едином автономном бинарном файле**) для инспекции приложений, подключённых к оконным серверам Linux (в первую очередь **Xorg / X11** и **XWayland**, с нативной диагностикой среды **Wayland** и GPU-буферов **DRM / DMA-BUF**).

### Ключевые возможности
- **Сводная таблица клиентов оконного сервера:** имя приложения (с корректным распознаванием Snap/Flatpak/контейнеров), `PID` (через ядро `SO_PEERCRED` / `XRes` v1.2 с защитой от переиспользования PID), `Client ID (XID base)`, статус процесса (`Running`, `Zombie`, `Stopped`, `Exited / Orphaned`), общее число серверных объектов, объём памяти / пиксмап-буферов, индикаторы утечек и временная метка с точностью до секунды (`YYYY-MM-DD HH:MM:SS`).
- **Детальная инспекция выбранного приложения:** полная разбивка по всем типам серверных объектов (`Cursor`, `Pixmap`, `Window`, `GC`, `Font`, `Colormap`, `Picture`, `GlyphSet`, `PictFormat`, `ShmSeg`, `Damage`, `Fence`, `SyncCounter` и др.), метрики GPU (`DRM/GEM/DMA-BUF`), окна клиента и расширенная отладочная панель.
- **Многоуровневое обнаружение утечек серверных ресурсов:**
  - неосвобождённые ресурсы **после завершения процесса** (`SetCloseDownMode(RetainPermanent/RetainTemporary)`, унаследованные открытые X11-сокеты без `FD_CLOEXEC`, `Zombie`/`D`-состояния, удержание ссылок композитором/WM);
  - утечки в реальном времени (алгоритм монотонного роста «нижней полки» / rolling floor, ловящий как непрерывные, так и ступенчатые утечки `Cursor`/`Pixmap`/`GC` без ложных срабатываний на обычном кэшировании рендера);
  - опциональная трассировка конкретных XID (`Create*` / `Free*`) через расширение X11 `RECORD`.
- **Единое ядро и строгая дисциплина обновления (DRY / KISS):**
  - В списке приложений данные **не автообновляются** — обновление выполняется строго вручную (клавиша в CLI / кнопка в GUI).
  - При выборе приложения данные **автообновляются ровно раз в 1 секунду** (монотонный тикер без дрейфа), сохраняя историю до **10 000 записей** (< 5 МиБ RAM, **новейшая запись всегда первой — индекс 0**) с экспортом всех записей в `.txt` (а также `.json`, `.csv` и санитизированный баг-репорт бандл).
- **Универсальность и целевые ОС:** **Astra Linux 1.7** (`glibc` 2.28, Fly, PARSEC/МРД/МКЦ/ЗПС), **Astra Linux 1.8** (`glibc` 2.36), **Ubuntu 24.04 LTS**, **Ubuntu 26.04 LTS** (Wayland + XWayland on-demand), удалённая работа по **SSH**, в **VM**, **RDP (`xrdp`)**, **VNC (`Xvnc`)**, а также переносимость исходного кода на архитектуры `amd64`, `arm64` (Байкал-М) и `e2k` (Эльбрус).
- **Автоматический CI/CD и релизы:** сборка универсального `.deb` (`glibc <= 2.28`, сжатие `dpkg-deb -Zxz` для совместимости с Astra Linux 1.7!) и архива исходного кода с `SHA256SUMS` при `push` в `main` с автоинкрементом минорной версии (`0.1`, `0.2`, `0.3`, …) и атомарной публикацией в GitHub Releases.

---

## Архитектурные инварианты (Production-Ready Guardrails)

Все задачи `002`–`022` обязаны соблюдать следующие принципы предотвращения ошибок и простоты поддержки:
1. **Строгая изоляция слоёв (`core` → `cli` / `gui`):** модуль `core` не зависит от `ratatui`, `crossterm`, `egui`, `winit` или `clap`. Вся бизнес-логика режимов (ручной список vs 1-секундное слежение, история 10 000 записей, расчёт дельт и Baseline) сосредоточена в едином `SessionController` в `core`.
2. **Нулевые жёсткие GUI-зависимости в ELF (`dlopen`-only GUI):** инспекция X11 работает через pure-Rust (`x11rb`) и `/proc` без линковки с `libX11.so`/`libxcb.so`, а графический режим (`--gui`) загружает системные графические библиотеки динамически через `dlopen` с fallback на программный рендеринг. Благодаря этому единый бинарник гарантированно запускается в CLI-режиме даже на минимальном headless-сервере по SSH без установленных X11/OpenGL библиотек.
3. **Запрет паник и зависаний:** в библиотечном коде `core` действует `#![deny(clippy::unwrap_used, clippy::expect_used)]`; все сокеты X11 имеют таймауты чтения/записи (чтобы зависший X-сервер никогда не блокировал инспектор навсегда); логирование `tracing` пишется во внутренний кольцевой буфер debug-панели (и опциональный лог-файл), никогда не ломая верстку TUI выводом в `stderr`.
4. **Фундамент ошибок, локализации и шрифтов с первого дня:** структурированный каталог ошибок `InspectorError` («Что произошло / Вероятная причина / Как исправить»), реестр ключей локализации (`RU`/`EN`) и поддержка кириллицы в GUI закладываются на базовом этапе (`003`–`007`), исключая повторное переписывание интерфейса на поздних этапах.
5. **Безопасность и приватность по умолчанию:** работа без `root`-прав, маркировка собственных соединений `[self]`, защита от гонок переиспользования PID через `(pid, starttime)` из `/proc/<pid>/stat` (парсинг через `rfind(')')`), обязательная маскировка секретов/куки `XAUTHORITY` и токенов в `cmdline` при экспорте баг-репортов.

---

### Правила работы с задачами (`/complete`)
- **Волны приоритетов:**
  - `Критический` — **Волна 1 (Ядро MVP, отказоустойчивый фундамент, единый бинарник CLI+GUI, E2E стенд утечек, автосборка `.deb` и документация):** задачи `002`–`010`.
  - `Высокий` — **Волна 2 (Промышленная эксплуатация: мульти-дисплей, SSH/RDP/VNC/0-мониторов, здоровье Xorg `MaxClients`, Baseline/Diff, Wayland/GPU DRM, JSON/CSV бандлы, CI Watchdog и `doctor`):** задачи `011`–`013`, `016`–`018`, `020`–`021`.
  - `Средний` — **Волна 3 (Глубокая трассировка XID `RECORD`, безопасная очистка `KillClient`, `config.toml` + runtime RU/EN, фаззинг парсеров и нагрузочные soak-тесты):** задачи `014`–`015`, `019`, `022`.
- При равном приоритете выбирается задача с наименьшим номером `№`, **у которой все задачи из поля `Зависимости` имеют статус `Finished`** (например, `010` выполняется перед `008`, так как `008` включает E2E-тест `demo-leak` в CI).
- Допустимые статусы: `Not finished`, `Postponed`, `Finished`.
- Детальная спецификация каждой задачи хранится в `docs/plan/items/item-*.md`.
- После выполнения задачи её статус меняется на `Finished`, а строка переносится в раздел **Выполненные задачи (Finished Tasks)**.

---

## Предстоящие задачи (Coming Tasks)

| № | Задача | Приоритет | Статус | Краткое описание | Документ |
|---|---|---|---|---|---|
| 003 | [Инфраструктура / Фундамент] Каркас Rust, bootstrap среды, строгие линтеры, базовый `InspectorError`, `tracing`-буфер и i18n-ключи | Критический | Not finished | DRY/KISS-архитектура слоёв, `scripts/bootstrap-dev.sh`, запрет `unwrap`/`expect` в `core`, `.pre-commit-config.yaml` + `scripts/check.sh`, единый каркас ошибок «что/почему/как исправить», in-memory логгер и реестр строк RU/EN. | [item-003-rust-project-setup-and-precommit.md](items/item-003-rust-project-setup-and-precommit.md) |
| 004 | [Ядро / Диагностика] Сборщик данных оконного сервера (таймауты, батчинг, `[self]`, контейнеры) и многоуровневый детектор утечек | Критический | Not finished | Конвейерный опрос `XRes` v1.2/v1.0 с `AtomCache` и таймаутами сокета, `ConnectionTarget`, приоритет `SO_PEERCRED` над `_NET_WM_PID`, защита от PID-reuse `(pid, starttime)`, 4 механизма post-exit утечек и rolling-floor детектор. | [item-004-window-server-collector-and-leak-detector.md](items/item-004-window-server-collector-and-leak-detector.md) |
| 005 | [Ядро / Сессия и История] Единый `SessionController`, компактный буфер 10 000 записей (< 5 МиБ) и атомарный экспорт в `.txt` | Критический | Not finished | Общий контроллер режимов (ручной список vs 1 с тикер `Instant` без дрейфа), интернирование `ResourceTypeId` для O(1) истории 10 000 снимков (новейшие сверху), таймстампы до секунды и потоковый экспорт с маскировкой секретов. | [item-005-monitoring-history-buffer-and-text-export.md](items/item-005-monitoring-history-buffer-and-text-export.md) |
| 006 | [CLI / UX] Интерактивный TUI и CLI: таблица, поиск `-a` с разрешением конфликтов, защита терминала, completions и man-страница | Критический | Not finished | TUI/CLI поверх `SessionController`, регистронезависимый `-a`, защита от `SIGPIPE`/`SIGHUP`/паник, поддержка `NO_COLOR`/`TERM=dumb`/ASCII-рамок, генерация shell completions и `man display-inspector.1`. | [item-006-cli-interface-interactive-and-app-filter.md](items/item-006-cli-interface-interactive-and-app-filter.md) |
| 007 | [GUI / Единый бинарник] Автономный GUI (`dlopen` + software fallback, кириллица с 1-го дня, виртуализация 10 000 строк и графики) | Критический | Not finished | Фоновый поток опроса без фризов UI, pre-flight проверка OpenGL/software-рендера для VM/RDP/VNC, встроенная поддержка кириллицы и HiDPI, виртуализированная таблица 10 000 записей, графики и `.desktop`/`.svg`/AppStream. | [item-007-single-binary-gui-application.md](items/item-007-single-binary-gui-application.md) |
| 010 | [Диагностика / Тестирование] Встроенный безопасный генератор тестовых утечек (`demo-leak`) и E2E-стенд под `Xvfb` | Критический | Not finished | Контролируемый стенд утечек `Cursor`/`Pixmap`/`GC` (включая `RetainPermanent` после выхода и сценарий унаследованного FD) для демонстрации и обязательных интеграционных автотестов в CI перед релизом. | [item-010-demo-leak-generator.md](items/item-010-demo-leak-generator.md) |
| 008 | [CI/CD / Упаковка] GitHub Actions: автоверсия `0.1+`, универсальный `.deb` (`glibc <= 2.28`, `-Zxz`), матрица ОС и атомарный Release | Критический | Not finished | Сборка совместимого `.deb` (`dpkg-deb --root-owner-group -Zxz`), проверка символов `GLIBC` и `lintian`, smoke-тест установки в контейнерах Debian 10/12 и Ubuntu 24/26, `src.tar.gz`, `SHA256SUMS` и draft-to-publish Release. | [item-008-github-actions-cicd-deb-and-release.md](items/item-008-github-actions-cicd-deb-and-release.md) |
| 009 | [Документация / README] Руководство пользователя и разработчика: Quickstart, архитектура, Astra PARSEC/ЗПС и Wayland | Критический | Not finished | Полный `README.md`: быстрая установка `.deb`, сборка на `amd64`/`arm64`/`e2k`, примеры CLI/GUI/`demo-leak`, шпаргалка режимов и решение проблем (`XAUTHORITY`, Wayland on-demand, PARSEC, ЗПС, VM). | [item-009-repository-readme-and-quickstart.md](items/item-009-repository-readme-and-quickstart.md) |
| 011 | [Ядро / Мульти-сессии] Автообнаружение дисплеев и куки `XAUTHORITY` (Mutter/KDE/GDM/Fly, `/tmp/.X11-unix/*`, `--display`) | Высокий | Not finished | Умный поиск всех X11/XWayland/Xvnc/Xrdp дисплеев и файлов `XAUTHORITY` (включая `/run/user/$UID/.mutter-Xwaylandauth.*` и `xauth_*` на Ubuntu 24/26), отличие SSH-проброса от локальных сессий и селектор дисплея. | [item-011-multi-display-and-session-switcher.md](items/item-011-multi-display-and-session-switcher.md) |
| 012 | [Ядро / Здоровье сервера] Мониторинг лимитов Xorg (29-бит `MaxClients`, исчерпание пула XID клиента, ТОП-5 и прокси-утечки WM) | Высокий | Not finished | Точный расчёт слотов `MaxClients` в 29-битном пространстве XID, контроль заполнения пула XID отдельных долгоживущих клиентов, осиротевших слотов, памяти пиксмапов и роста ресурсов композитора/WM. | [item-012-xorg-limits-and-maxclients-monitor.md](items/item-012-xorg-limits-and-maxclients-monitor.md) |
| 013 | [Ядро / UX] Режим «Снимок До / После» (Baseline & Diff) с фильтрацией шума | Высокий | Not finished | Фиксация базового снимка одной клавишей/кнопкой в списке и инспекторе приложения, расчёт чистого прироста `Δ vs Base`, фильтр «только изменившиеся», отметка на графике и экспорт сравнения. | [item-013-baseline-snapshot-and-diff-mode.md](items/item-013-baseline-snapshot-and-diff-mode.md) |
| 016 | [Ядро / GPU и Wayland] Инспекция GPU / DRM / DMA-BUF и нативных Wayland-клиентов через `/proc/<pid>/fd` и `fdinfo` | Высокий | Not finished | Метрики VRAM/GTT/System GPU (`i915`, `xe`, `amdgpu`, `nouveau`, `virtio_gpu`), подсчёт `dmabuf` дескрипторов и таблица нативных Wayland-клиентов (критично для Ubuntu 24.04 / 26.04) с деградацией на старых ядрах Astra 1.7. | [item-016-gpu-drm-dmabuf-and-wayland-fdinfo.md](items/item-016-gpu-drm-dmabuf-and-wayland-fdinfo.md) |
| 017 | [Ядро / Экспорт] Версионированный JSON / CSV, Markdown-буфер и санитизированный «Пакет диагностики для баг-репорта» | Высокий | Not finished | Машиночитаемый экспорт (`schema_version` в JSON, RFC-4180 CSV), копирование Markdown-таблицы для GitHub/Jira и архив `--export-bundle` со строгой очисткой секретов, токенов `cmdline` и `XAUTHORITY`. | [item-017-json-csv-export-and-diagnostic-bundle.md](items/item-017-json-csv-export-and-diagnostic-bundle.md) |
| 018 | [CLI / Автоматизация] QA/CI Watchdog-режим (`--watch-seconds`, `--until-exit`, `--fail-on-leak`, `--baseline-file`, пороги) | Высокий | Not finished | Автоматический регрессионный контроль утечек в CI/QA с пост-чеком после выхода процесса, сравнением с эталонным JSON-бейзлайном, гибкими порогами, автосохранением отчёта при `SIGTERM` и чёткими exit-кодами. | [item-018-qa-ci-watchdog-mode.md](items/item-018-qa-ci-watchdog-mode.md) |
| 020 | [Надёжность / Среды] Удалённая работа по SSH, 0/1/2+ дисплеев, мониторы вкл/выкл, VM/RDP/VNC и fault-injection матрица ошибок | Высокий | Not finished | Полная верификация работы по SSH, при 0/1/2+ дисплеях, DPMS/выключенных мониторах, в VM/RDP/VNC, сохранение 10 000 записей при обрыве или зависании X-сервера и 100% покрытие каталога `InspectorError`. | [item-020-remote-ssh-headless-rdp-vnc-and-resilient-errors.md](items/item-020-remote-ssh-headless-rdp-vnc-and-resilient-errors.md) |
| 021 | [Самодиагностика / UX] Встроенная команда `display-inspector doctor` для мгновенной проверки ОС, прав, сокетов и рендера | Высокий | Not finished | Односекундный чек-лист окружения без побочных эффектов: ОС, `glibc`, PARSEC/`hidepid`, X11/Wayland сокеты, `XAUTHORITY`, расширения `XRes`/`RECORD`/`RandR`, `/proc` `fdinfo` и готовность GUI (`dlopen`/GL/software). | [item-021-environment-doctor-and-self-check.md](items/item-021-environment-doctor-and-self-check.md) |
| 014 | [Ядро / Отладка] Живая лента X11-запросов `Create*` / `Free*` по конкретным XID (`RECORD` Inspector) | Средний | Not finished | Двухсоединительная неблокирующая архитектура `RecordEnableContext` / `RecordDisableContext`, учёт предсуществующих объектов, таблица неосвобождённых XID с возрастом и кольцевой буфер на 10 000 событий. | [item-014-x11-record-xid-call-inspector.md](items/item-014-x11-record-xid-call-inspector.md) |
| 015 | [Ядро / Управление] Безопасная очистка осиротевшего клиента (`XKillClient` с верификацией `(pid, starttime)` и `--dry-run`) | Средний | Not finished | Освобождение `RetainPermanent`-ресурсов мёртвых процессов с защитой от PID-reuse, блокировкой удаления себя/WM/композитора, предпросмотром `--dry-run` и контрольным замером освобождённой памяти. | [item-015-safe-orphan-client-reclaim.md](items/item-015-safe-orphan-client-reclaim.md) |
| 019 | [UX / Персонализация] Файл настроек XDG (`config.toml`) и мгновенное переключение языка интерфейса (`RU / EN`) | Средний | Not finished | Сохранение пользовательских предпочтений и порогов детектора в `config.toml` с валидацией и `--init-config`, полное переключение словарей RU/EN на лету поверх заложенного в `003` реестра i18n. | [item-019-config-file-and-ru-en-localization.md](items/item-019-config-file-and-ru-en-localization.md) |
| 022 | [Качество / Долговечность] Фаззинг парсеров, нагрузочный soak-тест (100 000 тиков без само-утечек), бенчмарки и регламент поддержки | Средний | Not finished | Property/fuzz-тесты для `/proc`, `.Xauthority`, `fdinfo` и `RECORD`, автоматический гейт отсутствия утечек RAM/FD у самого инспектора, аудит лицензий/CVE (`cargo deny`) и документация `CONTRIBUTING.md` / `SECURITY.md`. | [item-022-fuzzing-soak-benchmarks-and-maintenance.md](items/item-022-fuzzing-soak-benchmarks-and-maintenance.md) |

---

## Отложенные задачи (Postponed Tasks)

| № | Задача | Приоритет | Статус | Краткое описание | Документ |
|---|---|---|---|---|---|
| — | *Пока нет отложенных задач* | — | — | — | — |

---

## Выполненные задачи (Finished Tasks)

| № | Задача | Приоритет | Статус | Краткое описание | Документ |
|---|---|---|---|---|---|
| 001 | [Документация / Планирование] Создание системы трекинга задач (`docs/plan`) | Критический | Finished | Создана структура `docs/plan/README.md` с тремя таблицами (Предстоящие, Отложенные, Выполненные) и детализированные карточки задач в `docs/plan/items/`, совместимые со скиллом `/complete`. | [item-001-task-tracking-docs.md](items/item-001-task-tracking-docs.md) |
| 002 | [Архитектура / Исследование] Оконные серверы, библиотеки, совместимость ОС, ADR и превентивный разбор рисков | Критический | Finished | Созданы 5 документов в `docs/architecture/` с ADR-001…ADR-008, Mermaid-диаграммами, матрицей Astra 1.7/1.8 и Ubuntu 24.04/26.04, протоколами Xorg/XWayland/Wayland, выбором стека (`x11rb`/`ratatui`/`eframe`+`dlopen`), упаковкой `.deb` (`glibc <= 2.28`, `-Zxz`) и реестром рисков. | [item-002-architecture-os-window-servers-research.md](items/item-002-architecture-os-window-servers-research.md) |
