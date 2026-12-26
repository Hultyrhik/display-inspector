# Задача 031: [Верификация / Аудит] Харнесс сравнения с альтернативами (`compare-alternatives`), валидация выводов и реестр расхождений/пробелов

- **Приоритет:** Наивысший
- **Статус:** Finished
- **Зависимости:** `004`, `006`, `007`, `010`, `024`, `026`, `028`, `030`

## Цель
Автоматизированно и воспроизводимо сравнить реальные выводы `display-inspector` с проверенными эталонными инструментами Linux (из задачи `030`), чтобы:
1. убедиться, что **все числовые и текстовые значения валидны** (PID, XID, имена, размеры окон, счётчики объектов, байты пиксмапов и ресурсов, расширения сервера, мониторы/DPMS, сокеты/FD, GPU/Wayland);
2. выявить **чего не хватает** в `display-inspector` по сравнению с альтернативами (feature & debug-info gaps);
3. поймать **реальные ошибки, баги, двойной/неполный счёт памяти и пограничные дефекты** и зафиксировать их с точными командами воспроизведения для исправления в задаче `032`.

## Конкретные гипотезы, найденные при предварительном аудите кода (обязательно проверить!)
При изучении исходников перед постановкой задачи уже обнаружены точки риска, которые необходимо проверить сравнением с альтернативами:
1. **`crates/core/src/backend.rs` (`QueryResourceBytes`):** сейчас парсится только `size_val.size.bytes` (`u32`), а поля `ref_count`, `use_count` и `cross_references: Vec<ResourceSizeSpec>` из `x11rb_protocol::protocol::res::ResourceSizeValue` полностью отбрасываются. Сверить с `xrestop` на разделяемых пиксмапах и `Picture`/`GC`, ссылающихся на `Pixmap`.
2. **`crates/core/src/backend.rs` (`pixmap_bytes` vs `other_resource_bytes`):** сейчас `pixmap_bytes` вычисляется как `cur.max(raw.pixmap_bytes)` (сравнение `QueryResourceBytes(Pixmap)` и `QueryClientPixmapBytes`), а затем к нему прибавляется `other_resource_bytes`. Проверить против `xrestop -b` (использует `XResQueryClientPixmapBytes` + `XResQueryClientResources`) на сценариях `cursor`, `pixmap`, `gc`, `window`, `mixed` и `leak-orphan-retain`, исключив двойной счёт или занижение!
3. **`crates/core/src/backend.rs` (`read_xauth_bytes`):** выделяется `vec![0u8; usize::from(len)]` до проверки остатка входного буфера (связано с фаззингом в `022`).
4. **`src/cli/render_once.rs` (`truncate_chars` и колонки таблицы):** проверить выравнивание кириллицы/UTF-8, единицы измерения (`B`/`KiB`/`MiB` vs `K`/`M` в `xrestop`), отображение `-` для неизвестного PID и `WM_CLASS`/`_NET_WM_NAME` против `xlsclients -l` / `xprop`.
5. **`crates/core/src/system_info.rs`:** сверить вывод `--system-info --debug` с `xdpyinfo`, `xrandr --verbose`, `lsof`, `modetest`/`drm_info` и `wayland-info` (особенно в Wayland-сессии Ubuntu 26.04 без `DISPLAY`, при `Xvfb` и при 0 мониторов).

## Требования

### 1. Скрипт дифференциального сравнения `scripts/compare-alternatives.sh` + цель `make compare-alternatives`
Создать переиспользуемый скрипт (Bash + Python 3 stdlib — KISS, нулевые новые зависимости в Rust-бинарнике, использует список утилит из `scripts/debug-alternatives.sh` — DRY):
- **Режимы запуска:**
  - по умолчанию (`--xvfb`): запускает изолированный `Xvfb` с детерминированными фикстурами `display-inspector test-app` / `demo-leak` (`healthy-steady`, `demo-leak --resource cursor`, `demo-leak --resource pixmap`, `demo-leak --resource gc`, `leak-orphan-retain`, `inherit-fd-seconds`, окно с кириллическим заголовком) — полностью безопасно и воспроизводимо;
  - `--live`: **read-only** сравнение на текущей пользовательской сессии (`DISPLAY` / `WAYLAND_DISPLAY`, без вмешательства в чужие приложения и с обязательной маскировкой секретов `XAUTHORITY` и токенов `cmdline`!);
  - `--tool <name>`: выборочный запуск одной проверки (удобно при отладке);
  - `--json` / `--save-report <dir>` (по умолчанию `.agents/tmp/compare-report/` или `target/compare-report/`, убедиться что каталог в `.gitignore`!): сохраняет `summary.json`, санитизированные сырые дампы каждой утилиты и человекочитаемый `report.md`;
  - `--strict`: завершается с ненулевым кодом при `DIFF` / `ERROR` (по отсутствующим optional-утилитам всегда `SKIP`, никогда не падает!).
- **Матрица проверок (по каждой установленной альтернативе):**
  1. **`xrestop -b`** ↔ `display-inspector --probe-display` / `--once --debug`:
     - множество `client_id` (XID base), `PID`, счётчики объектов по типам (`Window`, `Pixmap`, `GC`, `Font`, `Cursor`, `Colormap`, `Picture`, `GlyphSet` и др.), `pixmap_bytes` и `total_estimated_bytes` (+ пост-выходной `RetainPermanent` слот!);
     - проверка, что расхождения `bytes` либо равны `0`, либо точно объяснены различием протокольных запросов (`QueryClientPixmapBytes` vs `QueryResourceBytes`, `ref_count`/`cross_references`).
  2. **`xlsclients -l`** ↔ `display-inspector --once --debug`:
     - все оконные клиенты из `xlsclients` найдены в `display-inspector`;
     - отдельно подсвечены безголовые/неоконные клиенты, которые `display-inspector` видит, а `xlsclients` пропускает;
     - сверка `WM_CLASS`, `WM_NAME`/`_NET_WM_NAME` (включая кириллицу) и `Machine`.
  3. **`xwininfo -root -tree` & `xprop`** ↔ `display-inspector --inspect-visual --debug` & `--once --debug`:
     - совпадение XID окон, дерева `parent -> child`, геометрии `(x, y, WxH)`, `depth`, `Mapped`/`Unmapped`, `OverrideRedirect`, `_NET_WM_PID`, `WM_CLASS`.
  4. **`xdpyinfo` & `xlsatoms`** ↔ `display-inspector --system-info --debug` & `--probe-display --debug`:
     - `vendor`, `release_number`, `protocol_version`, `resource_id_base`, `resource_id_mask`, список расширений (`X-Resource`, `RECORD`, `RANDR`, `RENDER`, `MIT-SHM`, `XFIXES`, `Composite`) и корректность разрешения атомов типов ресурсов.
  5. **`xrandr --verbose` (и `/sys/class/drm/*/status`)** ↔ `display-inspector --system-info --debug`:
     - имена коннекторов, статус connected/enabled, preferred mode, DPMS, поведение при 0 мониторах.
  6. **`lsof`** ↔ `display-inspector` (открытые X11/Wayland-сокеты, `/dev/dri/*`, `dmabuf`, сценарий `demo-leak --inherit-fd-seconds`).
  7. **`wayland-info` / `drm_info` / `modetest` / `glxinfo` / `eglinfo`** (при наличии и активной сессии) ↔ `display-inspector --system-info --debug`:
     - протоколы/outputs Wayland, драйверы GPU, DRM-узлы, OpenGL/EGL software fallback (`llvmpipe`).
  8. **`xtrace`** (при наличии, на коротком прогоне `test-app` / `demo-leak`):
     - контрольная сверка числа вызовов `CreateCursor`/`FreeCursor`, `CreatePixmap`/`FreePixmap`, `CreateGC`/`FreeGC` против дельт `display-inspector` и вердикта `LeakDetector`.
- **UI/UX-формат вывода в терминал:**
  - компактная цветная таблица (поддержка `NO_COLOR`, `--ascii`):
    `TOOL | CHECK | STATUS (MATCH / DIFF / GAP / SKIP / ERROR) | EXPECTED | ACTUAL | DELTA | NOTE`;
  - итоговый блок `MATCH / DIFF / GAP / SKIP / ERROR`, перечень команд для воспроизведения каждого `DIFF`/`ERROR` и путь к сохранённому полному отчёту/debug-дампам;
  - в `Makefile` добавить цель `compare-alternatives` (плюс `compare-alternatives-live` для read-only запуска на живой сессии).

### 2. Реальный прогон, разбор расхождений и отчёт `docs/architecture/alternatives-parity-report.md`
- Запустить `make compare-alternatives` (на `Xvfb` и read-only `--live`, при необходимости также через `scripts/virtual-lab.sh` для недоступных на хосте оконных серверов) со всеми доступными в среде альтернативами;
- Для **каждого** найденного `DIFF` / `GAP` / `BUG` провести корневой разбор (включая проверку 5 гипотез выше!) и классифицировать его в новом документе `docs/architecture/alternatives-parity-report.md`:
  - `MATCH` — подтверждено точное совпадение (с цифрами);
  - `BUG` — реальная ошибка расчёта/парсинга/отображения (идёт в немедленный фикс в задаче `032` с приоритетом и точным `file:line`);
  - `GAP-NOW` — небольшой, полезный DRY/KISS-пробел, который стоит закрыть в задаче `032` (например, показ `ref_count`/`use_count`/`cross_references` в `--debug` или недостающего расширения/атрибута);
  - `GAP-TRACKED` — крупная возможность, уже закреплённая за существующей задачей (указать точный `ID`: `012`, `014`, `016`, `021`, `025`, `029`);
  - `UNVERIFIED` — инструмент не установлен/недоступен в текущей среде (с командой установки `make install-debug-alternatives`).
- Перепроверить, что в сохранённых отчётах и `alternatives-parity-report.md` отсутствуют секреты (`XAUTHORITY` cookie, токены из `cmdline`).

## Тестирование и критерии приёмки
- [x] Создан `scripts/compare-alternatives.sh` и добавлены цели `compare-alternatives` / `compare-alternatives-live` в `Makefile`.
- [x] Все парсеры вывода альтернатив внутри `scripts/compare-alternatives.sh` покрыты коротким self-test режимом (`--self-test` на эталонных текстовых фикстурах `xrestop`, `xlsclients`, `xwininfo`, `xprop`, `xdpyinfo`, `xrandr`, `lsof` — работает даже если сами утилиты не установлены!).
- [x] Проведён реальный запуск сравнения (включая проверку 5 гипотез из кода) и создан полный отчёт `docs/architecture/alternatives-parity-report.md` с точными цифрами, классификацией `MATCH`/`BUG`/`GAP-NOW`/`GAP-TRACKED`/`UNVERIFIED` и командами воспроизведения.
- [x] `shellcheck scripts/compare-alternatives.sh`, санитарная проверка отсутствия секретов и `./scripts/check.sh` проходят без ошибок.

## Итоги выполнения
- Создан [scripts/compare-alternatives.sh](../../../scripts/compare-alternatives.sh) (Bash + Python 3 stdlib): режимы `--xvfb`, `--live`, `--tool`, `--json`, `--save-report`, `--strict`, `--self-test`, поддержка `NO_COLOR`/`--ascii`, автоматическая санитизация секретов.
- Добавлены цели `compare-alternatives` и `compare-alternatives-live` в `Makefile`.
- Выполнены прогоны `--self-test` (9/9), `--xvfb` (`MATCH=7 | DIFF=0 | GAP=0 | SKIP=7 | ERROR=0`) и `--live` (`MATCH=6 | DIFF=0 | GAP=1 | SKIP=7 | ERROR=0`).
- Подготовлен [docs/architecture/alternatives-parity-report.md](../../architecture/alternatives-parity-report.md): подтверждён реальный `BUG-01` (ложная классификация `Xvfb` как `XWayland` в `crates/core/src/backend.rs:1426-1452`), а также `GAP-01`..`GAP-03` для задачи `032`.
