# Отчёт паритета `display-inspector` с эталонными утилитами Linux

> Сформировано в рамках задачи [031](../plan/items/item-031-alternatives-comparison-harness-and-gap-audit.md) с помощью `scripts/compare-alternatives.sh` (`make compare-alternatives` / `make compare-alternatives-live`).
> Секреты (`XAUTHORITY` cookie, токены `cmdline`) полностью исключены/санитизированы.

## 1. Среда и условия прогона

- **ОС / ядро:** Ubuntu 26.04.1 LTS, `7.0.0-48-generic`, `x86_64`, `glibc 2.43`
- **Активная сессия:** `wayland / ubuntu:GNOME` (XWayland `:0`, 2 монитора: `DP-1` и `HDMI-A-1` `1920x1080`)
- **Установленные эталонные пакеты (`make check-debug-alternatives`):**
  - `x11-utils` (`7.7+7build1`): `xdpyinfo`, `xlsclients`, `xlsatoms`, `xwininfo`, `xprop`, `xkill`
  - `x11-xserver-utils` (`7.7+11build1`): `xrandr`, `xset`, `xauth`
  - `lsof` (`4.99.4+dfsg-2build2`)
- **Отсутствующие optional-пакеты (отмечены `UNVERIFIED` / `SKIP`):** `xrestop`, `mesa-utils` (`glxinfo`, `eglinfo`), `libdrm-tests` (`modetest`), `drm-info` (`drm_info`), `wayland-utils` (`wayland-info`), `xtrace`, `wmctrl`, `xdotool`, `vulkan-tools` (`vulkaninfo`).
  - Установка при необходимости: `make install-debug-alternatives` (debug-only, не влияет на сборку и `.deb`).

## 2. Результаты автоматизированных прогонов

### 2.1 Изолированный стенд (`--xvfb`, `:96`)
Фикстуры: `healthy-steady`, `demo-leak --resource cursor --count 8`, `demo-leak --resource pixmap --count 4 --pixmap-size 64x64`, `demo-leak --resource gc --count 5`.

| TOOL | CHECK | STATUS | EXPECTED | ACTUAL | DELTA | NOTE |
|---|---|---|---|---|---|---|
| `xrestop` | `client_counts_bytes` | `SKIP` | - | - | - | Не установлен (`make install-debug-alternatives`) |
| `xlsclients` | `client_coverage` | `MATCH` | `0 windowed` | `6 total` | `+6 non-windowed` | `display-inspector` видит все 4 фикстуры + `Xvfb` + `[self]` |
| `xwininfo` | `root_children` | `MATCH` | `4 windows` | `6 clients` | `0` | Все 4 окна фикстур найдены (`0x200000`..`0x800000`) |
| `xprop` | `window_props` | `MATCH` | `xid 0x600000` | `pid=497077` | `0` | `wm_class="display-inspector-demo-leak"` |
| `xdpyinfo` | `core_extensions` | `MATCH` | `23 total` | `6 checked` | `0` | `X-Resource`, `RECORD`, `RANDR`, `MIT-SHM`, `XFIXES`, `RENDER` совпали |
| `xlsatoms` | `atoms_available` | `MATCH` | `>0 atoms` | `242 atoms` | `0` | Таблица атомов доступна |
| `xrandr` | `connected_outputs` | `MATCH` | `1 connected` | `xvfb virtual` | `0` | Виртуальный выход `Xvfb` |
| `lsof` | `fixture_x11_sockets` | `MATCH` | `X96 in lsof` | `6 entries` | `0` | Серверный сокет `X96` виден в `lsof -n -U` |

Итог `--xvfb`: **MATCH=7 | DIFF=0 | GAP=0 | SKIP=7 | ERROR=0**.

Контроль точных чисел памяти на `--xvfb`:
- `demo-leak --resource pixmap --count 4 --pixmap-size 64x64`: `4 × 64 × 64 × 4 B = 65 536 B = 64.0 KiB` (фактический вывод: **`64.0 KiB`** — точное совпадение).
- `healthy-steady` (1 pixmap `64x64`): `16 384 B = 16.0 KiB` (фактический вывод: **`16.0 KiB`** — точное совпадение).
- Сумма по дисплею: **`80.0 KiB`** (точное совпадение).

### 2.2 Живая сессия (`--live`, read-only, XWayland `:0`)

| TOOL | CHECK | STATUS | EXPECTED | ACTUAL | DELTA | NOTE |
|---|---|---|---|---|---|---|
| `xlsclients` | `client_coverage` | `MATCH` | `3 windowed` | `14 total` | `+11 non-windowed` | `AmneziaVPN`, `ibus-x11`, `mutter-x11-frames` + 11 фоновых/системных |
| `xwininfo` | `root_children` | `MATCH` | `13 windows` | `14 clients` | `0` | Дерево окон XWayland разобрано |
| `xprop` | `window_props` | `MATCH` | `xid 0xc00004` | `pid=8752` | `0` | `wm_class="mutter-x11-frames"` |
| `xdpyinfo` | `core_extensions` | `MATCH` | `24 total` | `6 checked` | `0` | Все 6 базовых расширений совпали |
| `xlsatoms` | `atoms_available` | `MATCH` | `>0 atoms` | `541 atoms` | `0` | Таблица атомов доступна |
| `xrandr` | `connected_outputs` | `GAP` | `2 connected (DP-1, HDMI-1)` | `1 in --system-info` | `1` | XWayland называет выход `HDMI-1`, DRM sysfs — `card1-HDMI-A-1` |
| `lsof` | `display_sockets` | `MATCH` | `unix sockets` | `46 display/drm FDs` | `0` | Read-only снимок сокетов |

Итог `--live`: **MATCH=6 | DIFF=0 | GAP=1 | SKIP=7 | ERROR=0**.

## 3. Проверка 5 гипотез из предварительного аудита кода

| № | Гипотеза / место в коде | Статус | Вывод и классификация |
|---|---|---|---|
| 1 | `crates/core/src/backend.rs:943-950` (`QueryResourceBytes` отбрасывает `ref_count`, `use_count`, `cross_references`) | Подтверждено | **`GAP-NOW` (задача `032`):** поля `ref_count`, `use_count`, `cross_references` действительно не сохраняются и не показываются в `--debug`. Нужно сохранить их для диагностики разделяемых пиксмапов и `Picture`/`GC`. |
| 2 | `crates/core/src/backend.rs:1097-1126` (`pixmap_bytes = cur.max(raw.pixmap_bytes)` + `other_resource_bytes`) | Частично проверено | На неразделяемых пиксмапах (`Xvfb`) расчёт точный (`64.0 KiB` / `16.0 KiB`). Для разделяемых пиксмапов против `xrestop -b` требуется установка `xrestop` (**`UNVERIFIED`**). |
| 3 | `crates/core/src/backend.rs:1383-1389` (`read_xauth_bytes` выделяет `vec![0u8; usize::from(len)]` до проверки остатка) | Подтверждено | **`GAP-NOW` (задача `032`, связано с `022`):** хотя `len` ограничен `u16::MAX` (64 КиБ), лучше проверять остаток/лимит и безопасно обрывать чтение на повреждённом `.Xauthority` без лишних аллокаций. |
| 4 | `src/cli/render_once.rs:491` (`truncate_chars` и колонки таблицы) | Проверено | **`MATCH` / мелкое улучшение:** UTF-8/кириллица не паникует и обрезается по символам (`chars()`). Выравнивание `{:<26}` использует число `char`, а не display width (для широких CJK/emoji может сдвигаться). |
| 5 | `crates/core/src/system_info.rs` (сверка с `xdpyinfo`, `xrandr`, `lsof`, `modetest`, `wayland-info`) | Проверено | **`GAP-NOW` (задача `032`):** при `--live` XWayland `xrandr` отдаёт `HDMI-1`, а `system_info.rs` читает DRM-имя `card1-HDMI-A-1` — нужно нормализовать/сопоставлять алиасы коннекторов и показывать оба имени при расхождении. `modetest`/`drm_info`/`wayland-info` — `UNVERIFIED`. |

## 4. Реестр ошибок и пробелов для задачи `032` и бэклога

### `BUG` (немедленное исправление в задаче `032`)
1. **`BUG-01` (Высокий) — Ложное определение `Xvfb` как `XWayland`:**
   - **Где:** `crates/core/src/backend.rs:1426-1452` (`detect_display_server_kind`).
   - **Факт:** при запуске на изолированном `Xvfb :96` (с `WAYLAND_DISPLAY` unset, но унаследованным `XDG_SESSION_TYPE=wayland`) `display-inspector --once` вывел:
     `Display: :96 (XWayland)`.
   - **Причина:** `Xvfb` возвращает vendor `"The X.Org Foundation"`, поэтому `v.contains("xvfb")` не срабатывает, а проверка `xdg_session_type == "wayland"` выполняется без сверки фактического процесса сервера (`/proc/<server_pid>/comm == "Xvfb"`).
   - **Воспроизведение:** `XDG_SESSION_TYPE=wayland ./scripts/compare-alternatives.sh --xvfb`.

### `GAP-NOW` (компактные DRY/KISS-улучшения в задаче `032`)
1. **`GAP-01`:** сохранять и выводить в `--debug` поля `ref_count`, `use_count` и `cross_references` из `XRes QueryResourceBytes` (`crates/core/src/backend.rs:943-950`).
2. **`GAP-02`:** добавить защитную проверку длины/остатка в `read_xauth_bytes` (`crates/core/src/backend.rs:1383-1389`).
3. **`GAP-03`:** добавить сопоставление/алиас RandR ↔ DRM имён коннекторов (`HDMI-1` ↔ `card1-HDMI-A-1`) в `system_info.rs` / отчёте `compare-alternatives`.

### `GAP-TRACKED` (уже закреплены за существующими задачами)
- Глубокий контроль `MaxClients` / 29-бит пула XID → задача **`012`**.
- Трассировка X11 `Create*`/`Free*` по XID (аналог `xtrace`) → задача **`014`**.
- Метрики GPU / DRM / `DMA-BUF` и нативных Wayland-клиентов через `fdinfo` (аналог `drm_info`/`wayland-info`) → задача **`016`**.
- Самодиагностика окружения `display-inspector doctor` → задача **`021`**.
- Фаззинг парсеров `/proc` и `.Xauthority` → задача **`022`**.
- Вкладка GUI «Система и дисплей» поверх исправленных данных паритета → задача **`025`**.
- Визуальный 1:1 инспектор элементов и утечек → задача **`029`**.

### `UNVERIFIED` (не установлены в текущей среде)
- `xrestop`, `glxinfo`/`eglinfo`, `modetest`, `drm_info`, `wayland-info`, `xtrace`, `wmctrl`, `xdotool`, `vulkaninfo`.
- Команда установки (опционально, debug-only): `make install-debug-alternatives`.

## 5. Итоги исправлений задачи `032` («До → После»)

Все подтверждённые `BUG` и `GAP-NOW` из аудита `031` устранены с регрессионными юнит-тестами:

| Пункт | Было (`031`) | Стало (`032`) | Регрессионный тест |
|---|---|---|---|
| **`BUG-01`** (`Xvfb` → `XWayland`) | `Display: :96 (XWayland)` при унаследованном `XDG_SESSION_TYPE=wayland` | `Display: :96 (Xvfb)` (приоритет `/tmp/.X<N>-lock` + `/proc/<pid>/comm`) | `detect_display_server_kind_prefers_server_comm_over_inherited_wayland_env`, `parse_local_display_number_handles_standard_and_unix_forms` |
| **`GAP-01`** (`XRes` v1.2 `ref_count`/`use_count`/`cross_references`) | Поля отбрасывались, расхождения с `QueryClientPixmapBytes` не пояснялись | Поля сохраняются и выводятся в `--debug` (`xres_1_2`, `pixmap_bytes_diff`, `xres_1_0` fallback) | `backend.rs` (`poll_selected_clients`) |
| **`GAP-02`** (`read_xauth_bytes`) | Предвыделение `vec![0u8; len]` без верхнего порога | Проверка `MAX_XAUTH_FIELD_BYTES = 4096` + `reader.take(len).read_to_end(...)` | `xauth_reader_rejects_oversized_and_truncated_fields` |
| **`GAP-03`** (`xrandr` `HDMI-1` ↔ DRM `card1-HDMI-A-1`) | `--live`: `GAP` (`1 in --system-info` из `2 connected`) | `--live`: `MATCH` (`2 in --system-info`, вывод `card1-HDMI-A-1 (randr=HDMI-1)`) | `drm_connector_to_randr_alias_maps_hdmi_and_dp_names`, `synthetic_rootfs_collection_populates_categories_and_provenance` |

### Повторный прогон после исправлений (`2026-12-26`)
- **`./scripts/compare-alternatives.sh --xvfb --strict`:** `MATCH=7 | DIFF=0 | GAP=0 | SKIP=7 | ERROR=0` (заголовок: `Display: :96 (Xvfb)`).
- **`./scripts/compare-alternatives.sh --live --strict`:** `MATCH=7 | DIFF=0 | GAP=0 | SKIP=7 | ERROR=0` (`xrandr connected_outputs`: `2 connected`, `2 in --system-info`).

## 6. Self-test и команды воспроизведения

```bash
# Проверка всех парсеров без установки optional-утилит
./scripts/compare-alternatives.sh --self-test

# Изолированное сравнение под Xvfb
make compare-alternatives

# Read-only сравнение на текущей сессии
make compare-alternatives-live
```
