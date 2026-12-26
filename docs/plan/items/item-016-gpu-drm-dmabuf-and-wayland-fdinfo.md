# Задача 016: [Ядро / GPU и Wayland] Инспекция GPU / DRM / DMA-BUF и нативных Wayland-клиентов через `/proc/<pid>/fd` и `fdinfo`

- **Приоритет:** Высокий
- **Статус:** Finished
- **Зависимости:** `002`, `004`, `006`, `007`

## Цель
Сделать `display-inspector` по-настоящему универсальным на современных рабочих столах **Ubuntu 24.04 и Ubuntu 26.04 (Wayland по умолчанию)**, а также для OpenGL/Vulkan-приложений на **Astra Linux 1.7/1.8**: добавить pure-Rust инспекцию графических буферов ядра (**DRM / GEM / DMA-BUF** с дедупликацией разделяемых inode) и полноценную таблицу **нативных Wayland-клиентов** через `/proc`.

## Требования
1. **Безопасный pure-Rust сборщик `/proc` DRM / DMA-BUF / Wayland в `core`:**
   - Обход `/proc/<pid>/fd` и `/proc/<pid>/fdinfo/<fd>` с корректной обработкой `EACCES` / `ENOENT` (включая ограничения Astra Linux PARSEC / `hidepid=2` и AppArmor в Snap) без паник и с прозрачным статусом `AccessRestricted`.
   - Парсинг стандартных ключей Linux DRM `fdinfo` для всех распространённых драйверов (`i915`, `xe`, `amdgpu`, `nouveau`, `virtio_gpu`, `vmwgfx`, `v3d`, `panfrost`):
     - `drm-driver`, `drm-client-id`;
     - `drm-memory-vram`, `drm-memory-gtt`, `drm-memory-system`, `drm-total-*`, `drm-shared-*`, `drm-resident-*`, `drm-purgeable-*` (с парсингом единиц `KiB`, `MiB`, `B`).
   - **Инспекция и дедупликация `DMA-BUF` по `inode`:**
     - обнаружение файловых дескрипторов `anon_inode:dmabuf` (и `/dmabuf*`), чтение размера буфера (`size:` / `st_size`) и номера `inode` (`ino:`);
     - **предотвращение двойного счёта памяти:** так как один и тот же `DMA-BUF` разделяется между клиентом и композитором/Xorg, учитывать `inode` для раздельного показа `unique_dmabuf_count / bytes` и `shared_with_compositor_count`!
   - **Обнаружение нативных Wayland-клиентов (критично для Ubuntu 24.04 / 26.04):**
     - сопоставление открытых UNIX-сокетов процессов с путями `/run/user/$UID/wayland-*` (и связанными peer/inode записями в `/proc/net/unix`), что позволяет показать **все нативные Wayland-приложения** пользователя (Firefox, GNOME Terminal, Nautilus, Telegram, VS Code в режиме Wayland) даже тогда, когда список X11/XWayland пуст!
2. **Интеграция с поиском `-a`, детектором утечек и историей (10 000 записей):**
   - Расширить модель данных компактной структурой `GpuWaylandMetrics` (укладывающейся в бюджет памяти `HistoryBuffer` из `005`).
   - Подключить rolling-floor детектор утечек к монотонному росту числа дескрипторов `dmabuf_fd_count` и `drm_vram_bytes` / `drm_gtt_bytes` / `drm_system_bytes` (ловля утечек текстур/буферов Vulkan/OpenGL/Wayland!).
   - Позволить флагу `-a <NAME>` находить и инспектировать **нативные Wayland-приложения** (в режиме мониторинга их Wayland-сокетов, `DMA-BUF`, `DRM`-памяти и `VmRSS` с частотой 1 с и историей 10 000 записей!), честно поясняя, что приложение использует нативный протокол Wayland без X11 XID.
3. **Отображение в CLI и GUI:**
   - В списке клиентов (CLI и GUI): единое или переключаемое представление (`X11 / XWayland Clients` + `Native Wayland Clients` с бейджем протокола `[X11]`, `[XWayland]`, `[Wayland]`).
   - В экране выбранного приложения: блок **GPU / DRM / DMA-BUF** (на старых ядрах Astra Linux 1.7 без `drm-memory-*` аккуратно показывает доступный счётчик `DRM/DMA-BUF FDs` и статус `Kernel DRM fdinfo memory stats: N/A on kernel <ver>` в debug-панели).

## Критерии приёмки
- [x] Юнит-тесты парсера `fdinfo` на реальных фикстурах `i915`, `xe`, `amdgpu`, `nouveau`, `virtio_gpu`, `anon_inode:dmabuf` (с дедупликацией одинаковых `inode`!) и на старом формате `fdinfo` ядер Debian 10 / Astra 1.7.
- [x] Корректная обработка `EACCES` / `ENOENT` и распознавание нативных Wayland-клиентов в тестовом окружении сокетов.
- [x] На сессии Wayland (Ubuntu 24.04 / 26.04) `display-inspector` видит как XWayland, так и нативные Wayland-приложения пользователя.
- [ ] Метрики DRM/Wayland/FD перепроверены с `drm_info`, `modetest`, `wayland-info` и `lsof` (при наличии) через `make compare-alternatives` (задачи `030`–`032`, DRY) — отложено для хоста с установленными GPU/Wayland утилитами.
- [x] Все проверки `./scripts/check.sh` проходят без ошибок.

## Итоги реализации
- Создан pure-Rust модуль [`crates/core/src/gpu_wayland.rs`](../../../crates/core/src/gpu_wayland.rs):
  - типы `ClientProtocol` (`[X11]`, `[XWayland]`, `[Wayland]`), `GpuAccessStatus`, `DrmFdInfo`, `DmaBufInfo`, `GpuWaylandMetrics`, `NativeWaylandClient`, `UnixSocketEntry`;
  - парсеры `parse_drm_size_value`, `parse_drm_fdinfo` (`i915`, `xe`, `amdgpu`, `nouveau`, `virtio_gpu`, `vmwgfx`, `v3d`, `panfrost` + деградация на старых ядрах Astra 1.7 / Debian 10), `parse_dmabuf_fdinfo`, `parse_proc_net_unix`;
  - дедупликация `DMA-BUF` по `inode` и учёт `shared_with_compositor_count`;
  - обнаружение нативных Wayland-клиентов через `/run/user/$UID/wayland-*` и `/proc/net/unix` с синтетическими ID `0x8000_0000 | pid`.
- Интегрировано в `model.rs` (`protocol`, `gpu_metrics`), `history.rs` (компактные скалярные поля GPU/DRM/DMA-BUF в `TickRecord`, `< 5 MiB` на 10 000 записей), `leak.rs` (rolling-floor трекинг `GPU DMA-BUF FDs`, `GPU DRM VRAM/GTT/System`) и `backend.rs` (`X11Backend::poll_clients` / `poll_client_detail`).
- В CLI (`match_app.rs`, `render_once.rs`) и GUI (`views.rs`) добавлены бейджи протокола `[X11]`/`[XWayland]`/`[Wayland]` и блок **GPU / DRM / DMA-BUF**.
- Проверка: `./scripts/check.sh` **10/10 PASS** (104 core unit-теста + 66 binary unit-тестов + E2E + hygiene + shellcheck + build + smoke + local matrix).
