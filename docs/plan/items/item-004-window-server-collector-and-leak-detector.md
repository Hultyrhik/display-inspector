# Задача 004: [Ядро / Диагностика] Сборщик данных оконного сервера (таймауты, батчинг, `[self]`, контейнеры) и многоуровневый детектор утечек

- **Приоритет:** Критический
- **Статус:** Finished
- **Зависимости:** `002`, `003`

## Цель
Реализовать независимое от UI ядро (`core`) для быстрой, неблокирующей инспекции оконного сервера: получение списка всех клиентских приложений, полной разбивки серверных объектов и памяти, богатой отладочной информации, а также высокоточное **обнаружение утечек ресурсов** как в реальном времени (без ложных тревог на обычном кэшировании), так и **после завершения процесса** во всех реальных сценариях X11.

> **Граница ответственности (DRY):** Задача `004` реализует конвейерный опрос через `XRes` v1.2/v1.0, свойства окон `EWMH`/`ICCCM` и `/proc`, закладывая в модель данных расширяемое поле для сводки трассировки, тогда как сам потоковый перехватчик конкретных XID через расширение `RECORD` полностью реализуется в задаче `014` без дублирования кода.

## Требования

### 1. Унифицированная модель данных и параметры подключения (DRY)
- **`ConnectionTarget`:** абстракция параметров подключения (`display: Option<String>`, `xauthority: Option<PathBuf>`, `io_timeout: Duration` — по умолчанию `3s`), изначально готовая к мульти-дисплейному режиму (`011`) и работе по SSH (`020`).
- **`DisplayServerInfo`:**
  - тип среды (`Xorg`, `XWayland`, `WaylandOnly`, `Xvnc`, `Xrdp`, `Xvfb`, `Unknown`);
  - `DISPLAY`, `WAYLAND_DISPLAY`, `XDG_SESSION_TYPE`, `XDG_CURRENT_DESKTOP`, признак ленивого `XWayland on-demand` (сокет существует, но процесс `Xwayland` ещё не активен);
  - вендор и релиз X-сервера, версия протокола X11, `resource_id_base` и `resource_id_mask`, версия `XRes` (`1.0` / `1.2`), флаги доступности `RECORD`, `RandR`, `XFixes`, `MIT-SHM`, `RENDER`;
  - точное время снимка (`timestamp` с точностью до секунды) и длительность опроса (`poll_duration_ms`);
  - массив некритических предупреждений сбора (чтобы ошибка или исчезновение одного клиента никогда не роняли весь снимок).
- **`AppResourceSummary` (строка общей таблицы):**
  - имя приложения + флаг `is_self: bool` (собственные соединения `display-inspector` явно помечаются бейджем `[self]` и исключаются из ложных срабатываний авто-утечек);
  - признак контейнерного окружения (`Snap`, `Flatpak`, `Container`, `Native`), если обнаружено по `/proc/<pid>/cgroup` или путям исполнения;
  - `client_id` (XID base + mask в hex, например `0x02400000`);
  - `pid: Option<u32>`, уникальный идентификатор экземпляра процесса `ProcessIdentity { pid: u32, starttime_ticks: u64 }` и точный статус процесса (`Running`, `Sleeping`, `Stopped`, `Zombie`, `UninterruptibleDiskGpu`, `ExitedOrphaned`, `RetainedNoPid`, `RemoteOrRestricted`);
  - `total_objects`, `pixmap_bytes`, `other_resource_bytes`, `total_estimated_bytes`;
  - `leak_status` (`Ok`, `Growing`, `SuspectedLeak`, `OrphanedLeak`) и краткая причина вердикта.
- **`AppDetailedSnapshot` (полная карточка выбранного приложения):**
  - мета-информация процесса: `pid`, `ppid`, `uid`/user, `starttime_ticks`, `exe_path`, `cmdline`, состояние в `/proc/<pid>/stat`, `VmRSS`, список окон верхнего уровня (XID, заголовок `_NET_WM_NAME`/`WM_NAME`, `WM_CLASS`);
  - полная детерминированно отсортированная таблица всех типов объектов клиента (`Window`, `Pixmap`, `GC`, `Font`, `Cursor`, `Colormap`, `Picture`, `GlyphSet`, `PictFormat`, `ShmSeg`, `Damage`, `Fence`, `SyncCounter`, `PassiveGrab`, `Other(AtomName)`): `count`, `bytes` (`Option<u64>` / `u64` с явным отличием `0 B` от «размер не репортится сервером в XRes v1.0»), `delta_count`, `delta_bytes`;
  - список диагностических объяснений детектора утечек и сырых debug-полей (метод определения PID: `XResLocalClientPid` vs `EwmhNetWmPid` vs `Unknown`, список открытых X11-сокетов при наличии прав).

### 2. Высокопроизводительный и отказоустойчивый бэкенд X11 (`x11rb`)
- **Защита от зависшего X-сервера:** установка таймаутов чтения/записи (`SO_RCVTIMEO` / `SO_SNDTIMEO` или `poll` с таймаутом `io_timeout`) на сокет X11 — если Xorg завис на драйвере GPU или захвачен (`XGrabServer`), сборщик не блокируется навечно, а возвращает понятный `InspectorError::ServerTimeout`.
- **Конвейерный опрос (Pipelining) и `AtomCache`:**
  - отправка пачки X11-запросов (`QueryClientResources`, `QueryClientPixmapBytes`, `QueryResourceBytes`) для всех клиентов до ожидания ответов (1 `flush` вместо сотен последовательных round-trip!) + сессионный кэш `Atom -> Arc<str>` (с защитным верхним лимитом размера кэша `65_536` атомов);
  - целевое время полного опроса типичной сессии (50–100 клиентов) — **единицы миллисекунд**.
- **Приоритет определения PID и защита от ошибки PID-namespace (`kthreadd` / PID 2):**
  - всегда использовать `XRes` v1.2 `QueryClientIds` (`LocalClientPID`, транслируемый ядром Linux через `SO_PEERCRED` в реальный PID хоста!) как основной источник;
  - при fallback на `XRes` v1.0 использовать `_NET_WM_PID` **только** если `_NET_WM_CLIENT_MACHINE` совпадает с локальным хостом и `pid > 2` принадлежит пользовательскому процессу (а не потоку ядра из-за Flatpak/Docker namespace);
  - умное определение человекочитаемого имени для Snap/Flatpak/Electron/Python/Java обёрток (комбинация `WM_CLASS`, desktop-id, basename бинарника и `/proc/<pid>/comm`, чтобы вместо безликого `bwrap` или `python3` показывать реальное приложение).
- **Безопасный парсинг `/proc/<pid>/stat` и `/proc/<pid>/cmdline`:**
  - парсить `/proc/<pid>/stat` **исключительно через поиск первой `'('` и последней `')'` (`rfind(')')`)**, так как имя процесса `comm` может содержать пробелы и вложенные скобки (например, `(Web Content (1))`);
  - корректно обрабатывать пустой `/proc/<pid>/cmdline` (0 байт у зомби-процессов) и разделение по `\0`, а также ошибки `EACCES`/`ENOENT` (например, под Astra Linux PARSEC / `hidepid=2`) без паник.

### 3. Многоуровневый детектор утечек ресурсов (высокая точность без ложного шума)
1. **Детекция всех 4 сценариев утечек после остановки приложения (`Orphaned / Post-Exit Leak`):**
   - **Защита от PID Reuse:** процесс считается тем же самым **только** пока совпадает пара `(pid, starttime_ticks)` из `/proc/<pid>/stat`! Если PID пропал или его `starttime_ticks` изменился (ядро выдало тот же PID новому процессу!), старый процесс гарантированно признаётся завершённым.
   - **Сценарий A (`RetainPermanent` / `RetainTemporary`):** процесс завершился (или клиентский слот XRes не имеет живого локального PID при `xid_base != 0` на локальном сервере), но Xorg продолжает удерживать объекты (`Cursor`, `Pixmap`, `GC` и др.) → статус `OrphanedLeak` с точным списком зависших объектов.
   - **Сценарий B (Зомби / Зависший дескриптор):** процесс перешёл в `Z` (zombie) или остаётся в `D` при закрытых окнах, продолжая удерживать X11-сокет и серверные объекты → явное предупреждение с указанием состояния процесса.
   - **Сценарий C (Унаследованный FD сокета без `FD_CLOEXEC`):** при наблюдении за приложением его основной процесс (`_NET_WM_PID` или исходный наблюдаемый PID) завершился, но клиентский слот X11 остаётся живым из-за дочернего процесса, унаследовавшего открытый файловый дескриптор сокета → диагностическая подсказка о вероятной утечке дескриптора без `FD_CLOEXEC`.
   - **Сценарий D (Чистый выход vs Утечка при переходе `Running → Exited`):** при 1-секундном слежении за выбранным приложением фиксировать момент завершения процесса; если его XID-база осталась в `XRes` с объектами — критическое событие `OrphanedLeak`; если исчезла — событие чистого освобождения с сохранением финального снимка.
2. **Детекция утечек в реальном времени методом «монотонного роста нижней полки» (Rolling-Floor Detector):**
   - отслеживание не только мгновенных тиков подряд, но и скользящего минимума (`rolling_floor` на подокнах времени, например по 10–15 с) и чистого наклона (`объектов/мин`, `байт/мин`);
   - **почему это важно:** обычное изменение размера окна даёт колебания кэша пиксмапов (`12 → 20 → 12` — нижняя полка `12` стабильна, ложной тревоги нет!), тогда как ступенчатая утечка курсора раз в 10 секунд (`4 → 4 → 5 → 5 → 6`) монотонно поднимает нижнюю полку (`4 < 5 < 6`) и гарантированно ловится как `SuspectedLeak` даже по объектам с `bytes == 0`!
   - профили чувствительности по типам ресурсов: строгие пороги для `Cursor`, `GC`, `Colormap`, `Font`, `ShmSeg` и адаптивные пороги для `Pixmap`, `Picture`, `Window`;
   - генерация человекочитаемого обоснования каждого срабатывания.

## Тестирование и критерии приёмки
- [x] Слой сбора изолирован за trait `DisplayBackend` + реальный `X11Backend` + детерминированный `MockBackend`.
- [x] Юнит-тесты покрывают:
  - парсинг `/proc/<pid>/stat` с пробелами и скобками в `comm` (`(My (Test) App)`), пустой `cmdline`, защиту от PID-reuse при смене `starttime_ticks`;
  - приоритет `LocalClientPID` над контейнерным `_NET_WM_PID = 2` и fallback на `XRes` v1.0;
  - маркировку собственных соединений `[self]`;
  - обнаружение ступенчатой и непрерывной утечки `Cursor` (в том числе при `bytes == 0`) и отсутствие ложной тревоги на пилообразном кэшировании `Pixmap`;
  - обнаружение неосвобождённых объектов после завершения процесса (`OrphanedLeak`) и устойчивость к исчезновению клиента посреди опроса (`BadValue`/`BadWindow`).
- [x] Интеграционный тест под `Xvfb` (при наличии `Xvfb` в среде) подтверждает подключение, конвейерный сбор `XRes` и поимку оставленных `RetainPermanent`-курсоров.
- [x] Все проверки `./scripts/check.sh` проходят без предупреждений (`unwrap`/`expect` отсутствуют в рабочем коде `core`).

## Итоги реализации и верификации
- **Модули `crates/core/src/`:**
  - `model.rs` — `ConnectionTarget` (таймаут по умолчанию `3s`), `DisplayServerInfo`, `ExtensionCapabilities`, `AppResourceSummary`, `AppDetailedSnapshot` (включая резервное поле `trace_summary: Option<TraceSummary>` для задачи `014`), `ResourceKind` (детерминированная сортировка), `ResourceBreakdownRow` (`bytes: Option<u64>` различает `0 B` и отсутствие отчёта в `XRes` v1.0), `WindowInfo`, `ProcessIdentity`, `ProcessStatus`, `LeakStatus`, `ContainerKind`, `PidSource`.
  - `procfs.rs` — безопасный парсер `/proc/<pid>/stat` строго через `find('(')` и `rfind(')')`, `parse_proc_cmdline` (поддержка пустых буферов у zombie), `verify_process_identity` по `(pid, starttime_ticks)`, `is_kernel_thread` (защита от `kthreadd`/PID 2), `detect_container` (`Snap`/`Flatpak`/`Container`/`Native`), `resolve_app_name` (разворачивание обёрток `bwrap`/`python3`/`java`/`electron`), чтение открытых X11/Wayland сокетов из `/proc/<pid>/fd` + `/proc/net/unix`.
  - `leak.rs` — `LeakDetector` и `LeakDetectorConfig`: все 4 сценария post-exit утечек (`RetainPermanent`/`RetainTemporary`, `Zombie`/`D`/`T`, унаследованный FD сокета без `FD_CLOEXEC`, переход `Running -> Exited` с `WatchLifecycleEvent::CleanExit` / `OrphanedLeakDetected`), rolling-floor детектор со строгим (`Cursor`, `GC`, `Colormap`, `Font`, `ShmSeg`) и адаптивным (`Pixmap`, `Picture`, `Window`, др.) профилями, исключение `[self]`.
  - `backend.rs` — `DisplayBackend`, ограниченный `AtomCache` (`65_536` записей), обёртка `TimedStream` поверх `x11rb::rust_connection::DefaultStream` с реальным `rustix::event::poll` таймаутом (100% safe Rust, `unsafe_code = "deny"`), конвейерный `X11Backend` (`XRes` v1.2/v1.0, приоритет `LocalClientPID` над `_NET_WM_PID`, устойчивость к `BadValue`/`BadWindow`, чтение явного `XAUTHORITY` без утечки куки), `MockBackend`.
- **Интеграционный тест:** `crates/core/tests/xvfb_integration.rs` подтверждает подключение к реальному `Xvfb`, конвейерный сбор `XRes` v1.2, маркировку `[self]` и поимку 12 `RetainPermanent`-курсоров завершённого дочернего процесса как `OrphanedLeak` (0.17s).
- **Проверки:** `readelf -d bin/display-inspector` подтверждает отсутствие `libX11`/`libxcb`/`libGL`; `./scripts/check.sh` (8/8 шагов, 43 юнит-теста `core` + 2 `cli` + `xvfb_integration`) и `pre-commit run --all-files` прошли без ошибок.
