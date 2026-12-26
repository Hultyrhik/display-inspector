# Задача 028: [Ядро / Визуальная инспекция] Захват визуального содержимого окон, отдельных `Pixmap`/`Cursor` элементов (1:1 RGBA) и атрибуция утекающих элементов

- **Приоритет:** Наивысший
- **Статус:** Finished
- **Зависимости:** `004`, `026`
- **Блокирует:** `029`

## Цель
Реализовать в UI-независимом ядре `crates/core` (строго по ADR-001, pure Rust на базе `x11rb`, **без C-библиотек и без `unsafe`**) безопасный движок визуальной инспекции элементов конкретного приложения:
1. **Что отображает программа:** перечисление дерева окон клиента (`Window` + дочерние под-окна) и захват их реального растрового изображения в **полном нативном размере 1:1 (RGBA)**;
2. **Каждый отдельный серверный элемент:** перечисление конкретных `XID` клиента (`Window`, `Pixmap`, `Cursor`, `Picture`, `GC`, `Font`, `Colormap` и др. через `XRes` v1.2 `QueryResourceBytes` + `QueryTree` + `XFixes`) и захват 1:1 RGBA-буфера **каждого отдельного `Pixmap` (включая offscreen-пиксмапы и осиротевшие `RetainPermanent`-пиксмапы после выхода процесса!)**, каждого видимого `Window` и активного `Cursor` (с точкой hotspot!);
3. **Как выглядят утекающие элементы:** атрибуция каждого элемента статусом утечки (`Baseline`, `NewSinceWatch`, `SuspectedLeak`, `OrphanedLeak`), подсчёт возраста в секундах и **автоматическая кластеризация одинаковых утёкших изображений по хэшу содержимого** (например: `×18 одинаковых Pixmap 128×128 — 1.1 MiB впустую`).

## Требования

### 1. Модели данных визуальной инспекции (`crates/core/src/visual.rs`)
- `CapturedImage`: `width: u32`, `height: u32`, `rgba: Vec<u8>` (строго `width * height * 4` байт), `content_hash: u64` (детерминированный 64-бит FNV-1a для мгновенной группировки дубликатов), `pixel_summary: PixelContentSummary` (`is_fully_transparent`, `solid_color: Option<[u8; 4]>`, `non_transparent_pixels`, `estimated_raw_bytes`), `hotspot: Option<(u16, u16)>` (для курсоров).
- `VisualCaptureStatus`:
  - `Captured { method: CaptureMethod, latency_us: u64 }` (`CompositeBackingPixmap` | `DirectWindowGetImage` | `PixmapGetImage` | `XFixesActiveCursor`);
  - `OpaqueProtocolObject { reason: String }` — честное объяснение для объектов, чьи пиксели не отдаются протоколом X11 (`Cursor` без активного `XFixes`, `GC`, `Font`, `ShmSeg`) или изолированы в нативном Wayland;
  - `SkippedLimit { reason: String }` — превышение защитного лимита `max_dimension` / `max_bytes_per_element` / `max_elements`;
  - `Unavailable { reason: String }` — не отображённое окно (`Unmapped`), исчезнувший `XID` (`BadDrawable`/`BadMatch`) или иная безопасная причина.
- `ElementLeakState`: `Baseline`, `FirstSeen`, `NewSinceBaseline`, `SuspectedLeak`, `OrphanedLeak` + `first_seen_at` (таймстамп до секунды) + `age_seconds: u64`.
- `VisualElementEntry`:
  - `xid: u32`, `resource_kind: ResourceKind`, `title_or_label: String`, `parent_xid: Option<u32>`;
  - `geometry: Option<ElementGeometry>` (`x`, `y`, `width`, `height`, `depth`, `mapped`, `override_redirect`);
  - `server_bytes: Option<u64>`, `capture_status: VisualCaptureStatus`, `image: Option<CapturedImage>`;
  - `leak_state: ElementLeakState`, `duplicate_group_id: Option<u64>`, `duplicate_count: usize`, `debug_notes: Vec<String>`.
- `ClientVisualSnapshot`:
  - `timestamp`, `client_id`, `pid`, `app_name`, `client_leak_status`, `elements: Vec<VisualElementEntry>`, `duplicate_clusters: Vec<DuplicateVisualCluster>`, `capture_stats: VisualCaptureStats` (общее время, сколько захвачено пиксельно/opaque/skipped/errors, доступность `XComposite`/`XFixes`/`XRes` v1.2).

### 2. Pure-Rust декодер X11 `ZPixmap` и экспорт PNG без новых зависимостей
- Реализовать чистую функцию декодирования сырого ответа `GetImage(ZPixmap)` в прямой `RGBA8` (`decode_zpixmap_to_rgba`):
  - поддержка глубин `32` (ARGB/XRGB/ABGR), `24` (RGB/BGR 24-бит и 32-бит bpp с масками `red_mask`/`green_mask`/`blue_mask`), `16` (`RGB565`/`RGB555`), `8` (grayscale) и `1` (монохромные 1-бит маски/курсоры `LSBFirst` и `MSBFirst`);
  - строгий учёт `scanline_pad`, `bits_per_pixel` из `Setup::pixmap_formats` и `image_byte_order` (без единой паники на усечённых/некорректных буферах — возвращается `InspectorError::UnexpectedProtocolState`).
- Реализовать чистую функцию конвертации `XFixesGetCursorImage` (premultiplied ARGB `Vec<u32>`) → straight `RGBA8` + `hotspot`.
- Реализовать компактный pure-Rust кодировщик PNG (`encode_rgba_to_png`: валидный PNG с CRC32 + zlib stored blocks + Adler-32, ~90 строк безопасного Rust, **0 новых внешних крейтов**!), чтобы CLI (`--dump-visual`) и GUI (`Save PNG` в `029`) сохраняли любой элемент в стандартный `.png` 1:1.

### 3. Безопасный захват через `X11Backend` и трекер утекающих элементов
- Добавить в `x11rb` фичу `composite` (уже присутствует в закэшированном `x11rb 0.13.2`, 0 сетевых загрузок).
- Реализовать `VisualCaptureConfig` с жёсткими защитными лимитами:
  - `max_dimension: u32` (по умолчанию `4096`), `max_bytes_per_element: usize` (по умолчанию `64 MiB`), `max_elements: usize` (по умолчанию `64` с поддержкой пагинации/фильтра `only_leaking: bool`), `include_windows: bool`, `include_pixmaps: bool`, `include_active_cursor: bool`, `include_opaque_metadata: bool`.
- Реализовать `ElementLeakTracker`:
  - запоминает набор `XID`, существовавших в момент старта наблюдения / Baseline;
  - помечает вновь появившиеся и не освобождённые `XID` как `NewSinceBaseline` → `SuspectedLeak` (при росте или подтверждённой утечке клиента);
  - если клиент перешёл в `OrphanedLeak` (`RetainPermanent` / унаследованный FD после выхода процесса), автоматически помечает **все оставшиеся элементы клиента** как `OrphanedLeak` — при этом **каждый осиротевший `Pixmap` всё равно захватывается в 1:1 RGBA**, чтобы пользователь буквально видел, что именно утекло после закрытия программы!
  - строит `DuplicateVisualCluster` (группировка одинаковых захваченных изображений по `content_hash` + `W×H` с расчётом суммарной потраченной памяти).
- Добавить опциональный метод в `X11Backend` (`capture_client_visuals`) и CLI-режим `display-inspector --inspect-visual --client-id <HEX> [--dump-visual <DIR>] [--only-leaking]` для быстрой проверки из терминала и автотестов.

## Тестирование и критерии приёмки
- [x] Юнит-тесты декодера `decode_zpixmap_to_rgba` покрывают 32-бит ARGB/XRGB, 24-бит RGB/BGR, 16-бит RGB565, 8-бит, 1-бит (LSB/MSB), усечённые буферы и `XFixes` premultiplied→straight alpha.
- [x] Юнит-тесты `encode_rgba_to_png` подтверждают валидную сигнатуру PNG, чанки `IHDR`/`IDAT`/`IEND`, CRC32 и Adler-32.
- [x] Юнит-тесты `ElementLeakTracker` и `DuplicateVisualCluster` проверяют переходы `Baseline` → `NewSinceBaseline` → `SuspectedLeak` → `OrphanedLeak`, группировку одинаковых утёкших пиксмапов и защиту лимитами `VisualCaptureConfig`.
- [x] Интеграционный тест под `Xvfb` (`crates/core/tests/visual_capture_e2e.rs`): запускает тестовые приложения `healthy-steady`, `leak-pixmap` и `leak-orphan-retain`, захватывает реальное `Window` и offscreen/осиротевшие `Pixmap` в 1:1 RGBA, сверяет точные RGB-пиксели с нарисованным паттерном, проверяет кластеризацию дубликатов и экспорт валидного PNG!
- [x] `./scripts/check.sh` и `pre-commit run --all-files` проходят на 100% без предупреждений.

## Итоги реализации и заметки
- **Модуль визуальной инспекции (`crates/core/src/visual.rs`):** реализованы модели (`CapturedImage`, `VisualElementEntry`, `DuplicateVisualCluster`, `ClientVisualSnapshot`, `VisualCaptureConfig`), pure-Rust декодер `decode_zpixmap_to_rgba` (32/24/16/8/1-бит, LSB/MSB, маски каналов), декодер активного курсора `decode_xfixes_cursor_argb_to_rgba` (un-premultiply + hotspot), zero-dependency PNG-кодировщик `encode_rgba_to_png` (CRC-32, zlib stored blocks, Adler-32), трекер утекающих XID `ElementLeakTracker` и группировщик дубликатов `cluster_duplicate_visuals`.
- **Интеграция в `X11Backend` и CLI (`crates/core/src/backend.rs`, `src/cli/mod.rs`, `Cargo.toml`):** включена фича `composite` у `x11rb`, добавлен `X11Backend::capture_client_visuals` (дерево окон + `XComposite`/`GetImage` + `XRes` v1.2 `Pixmap`/`Cursor`/`Other` + `XFixesGetCursorImage`) и CLI-режим `--inspect-visual [--client-id <HEX>] [--dump-visual <DIR>] [--only-leaking]`.
- **Тесты (`crates/core/src/visual.rs`, `crates/core/tests/visual_capture_e2e.rs`):** 4 юнит-теста декодеров/PNG/трекера/кластеризации + E2E-тест под `Xvfb` для осиротевших `RetainPermanent` пиксмапов.
