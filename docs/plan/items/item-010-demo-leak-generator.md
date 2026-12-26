# Задача 010: [Диагностика / Тестирование] Интерактивный генератор эталонных утечек и тестовых сценариев (`demo-leak`) и расширенный E2E-стенд под `Xvfb`

- **Приоритет:** Наивысший
- **Статус:** Finished
- **Зависимости:** `004`, `006`, `007`, `026`
- **Блокирует:** `008` (выполняется перед `008`, чтобы релизный CI с версии `0.1` гонял полноценный E2E-тест утечек!)

## Цель
Поверх единого движка тестовых приложений `core::fixtures` из задачи `026` (100% DRY — без дублирования X11-генераторов!) предоставить пользователю интерактивную команду `display-inspector demo-leak` (включая визуально отрисованные утекающие `Pixmap`/`Window`, наглядно видимые в визуальном инспекторе `029`), а также обязательные релизные E2E-тесты под `Xvfb` для CI в задаче `008`.

## Требования
1. **CLI-интерфейс в едином бинарнике (`display-inspector demo-leak`):**
   - Параметры:
     - `--resource <cursor|pixmap|gc|window|mixed>` (по умолчанию `cursor`);
     - `--count <N>` — общее число создаваемых объектов (по умолчанию `30`, жёсткий защитный потолок `2000` и лимит суммарного размера тестовых пиксмапов `64 MiB`, переопределяемый только явным флагом `--allow-large`, чтобы никогда случайно не повесить рабочий Xorg пользователя!);
     - `--rate <N>` — скорость создания объектов в секунду (по умолчанию `5`, идеально видна на 1-секундном графике и в истории);
     - `--staircase-interval-secs <S>` — опциональный ступенчатый режим (например, пачка раз в `5` секунд с паузами) для демонстрации работы rolling-floor детектора;
     - `--hold-seconds <S>` — сколько секунд удерживать соединение перед выходом;
     - `--retain-after-exit` — вызвать `SetCloseDownMode(RetainPermanent)` перед завершением процесса, оставляя ресурсы в памяти X-сервера после выхода (для проверки `OrphanedLeak`);
     - `--inherit-fd-seconds <S>` — опциональный сценарий классического бага Linux: породить лёгкий дочерний процесс, удерживающий открытый FD X11-сокета на `S` секунд после завершения родителя (демонстрация утечки из-за отсутствия `FD_CLOEXEC` с гарантированным автозавершением ребёнка через `S` секунд!);
     - `--cleanup` — эталонный «здоровый» режим: явно освободить все созданные ресурсы (`FreeCursor`/`FreePixmap`/`FreeGC`) перед выходом (контрольный тест на отсутствие ложных срабатываний).
2. **Безопасность, прозрачность и самоочистка UX:**
   - Выводить в терминал с таймстампами до секунды: свой `PID`, `Client ID (XID base)`, счётчик созданных объектов и **готовую команду для второго терминала**:
     `display-inspector -a display-inspector --pid <PID>` (или `--id <XID>`).
   - При использовании `--retain-after-exit` явно печатать оставленный `XID base` и подсказку, как освободить эти тестовые ресурсы без перезапуска X-сервера (включая встроенный флаг `--cleanup-xid <XID>` в `demo-leak` / будущую команду из `015`!).
   - Обработка `SIGINT` / `SIGTERM`: в обычном режиме — немедленно освободить созданные тестовые ресурсы и чисто выйти; в режиме `--retain-after-exit` — предупредить об оставленном `XID base`.
   - Задать окну/соединению `demo-leak` отчётливое имя `WM_CLASS` / `_NET_WM_NAME` = `"display-inspector-demo-leak"`, чтобы в таблице клиентов его было мгновенно видно отдельно от основного инспектора `[self]`!
3. **Автоматический E2E тестовый стенд под `Xvfb`:**
   - Реализовать интеграционные тесты (`tests/e2e_xvfb_leaks.rs`), которые автоматически поднимают изолированный экземпляр `Xvfb` на свободном дисплее (пропускаясь только с явным предупреждением локально, если `Xvfb` не установлен, но **обязательно выполняясь в CI**):
     1. Тест живого роста `Cursor` (`demo-leak --resource cursor`) → детектор фиксирует рост и точное число курсоров;
     2. Тест утечки после завершения (`demo-leak --resource cursor --count 15 --retain-after-exit`) → после выхода процесса `display-inspector` обнаруживает `OrphanedLeak` с `Cursor >= 15`, а затем тестовая очистка `KillClient` освобождает слот;
     3. Контрольный тест чистого клиента (`demo-leak --cleanup`) → после выхода `OrphanedLeak` отсутствует (`0` ложных срабатываний).

## Критерии приёмки
- [x] `display-inspector demo-leak --resource cursor --count 25 --rate 5` наглядно отображается в CLI и GUI как клиент `display-inspector-demo-leak` с ежесекундным ростом `Cursor`.
- [x] Защитные лимиты (`--count`, память пиксмапов) протестированы юнит-тестами и предотвращают перегрузку X-сервера.
- [x] Режим `--retain-after-exit` гарантированно воспроизводит `OrphanedLeak` после завершения процесса, а `--cleanup-xid` позволяет тут же убрать тестовый мусор.
- [x] Все 3 E2E-сценария под `Xvfb` и `./scripts/check.sh` проходят без ошибок.

## Результаты выполнения и верификации
- **Единый движок (`crates/core/src/fixtures.rs`, `crates/core/src/lib.rs`, `crates/core/src/backend.rs`):**
  - Добавлены `DemoLeakResource` (`cursor`/`pixmap`/`gc`/`window`/`mixed`), `DemoLeakConfig`, `DemoLeakSummary`, `demo_leak_pacing`, `run_demo_leak` и константа `DEMO_LEAK_APP_NAME = "display-inspector-demo-leak"` (100% DRY поверх `fixtures.rs`, повторное использование `DEFAULT_MAX_OBJECTS`, `DEFAULT_MAX_PIXMAP_BYTES`, `DEFAULT_MAX_HOLD_MS`, `generate_test_pattern_bgra`, `draw_pattern_to_drawable`, `cleanup_retained_client`, `load_xauth_credentials`).
  - Реализованы: визуальная отрисовка паттернов для `Pixmap`/`Window` (половина дубликатов предупредительных полос для кластеризации утечек), UTF-8 `_NET_WM_NAME` + `WM_CLASS` + `_NET_WM_PID`, режим пауз `--staircase-interval-secs`, безопасная передача сокета `--inherit-fd-seconds` через `OwnedFd::try_clone_to_owned()` + `Stdio::from(fd)` (0 строк `unsafe`), `--retain-after-exit` с предупреждением и командой `--cleanup-xid`, обработка `SIGINT`/`SIGTERM` с немедленной очисткой в обычном режиме.
- **CLI-подкоманда (`src/cli/args.rs`, `src/cli/mod.rs`):**
  - Добавлена подкоманда `display-inspector demo-leak` со всеми флагами (`--resource`, `--count`, `--rate`, `--staircase-interval-secs`, `--hold-seconds`, `--pixmap-size`, `--retain-after-exit`, `--inherit-fd-seconds`, `--cleanup`, `--allow-large`, `--cleanup-xid`, скрытый `--internal-hold-fd-seconds`).
  - Построчный вывод с локальными таймстампами `YYYY-MM-DD HH:MM:SS`, `PID`, `Client ID (XID base)` и готовой командой `display-inspector -a display-inspector --pid <PID>` (или `--id <XID>`).
- **E2E-стенд под `Xvfb` (`tests/e2e_xvfb_leaks.rs`):**
  - 4 сценария: `e2e_demo_leak_live_cursor_growth`, `e2e_demo_leak_retain_after_exit_and_cleanup`, `e2e_demo_leak_cleanup_control_no_false_positives`, `e2e_demo_leak_inherit_fd_auto_expires` (в CI или при `DISPLAY_INSPECTOR_REQUIRE_XVFB=1` отсутствие `Xvfb` валит тест; локально в песочнице без UNIX-listener корректно пропускается с предупреждением).
  - При первом реальном прогоне под `Xvfb` выявлены и исправлены: (1) баг условия `created_total < batch_end` в `run_demo_leak`, из-за которого при `burst_size == 1` не выполнялась задержка `--rate` (исправлено на `created_total < config.count`); (2) переиспользование освободившегося XID-слота подключением инспектора (`is_self == true`) в контрольном тесте `--cleanup`.
- **Проверки:**
  - `DISPLAY_INSPECTOR_REQUIRE_XVFB=1 cargo test --test e2e_xvfb_leaks -- --nocapture` — **PASS** (4/4 под реальным `Xvfb`, 5.30s).
  - `./scripts/check.sh` — **PASS** (8/8 шагов: `fmt`, `clippy --all-features`, `clippy --no-default-features`, все тесты workspace, гигиена/ссылки, `shellcheck`, `virtual-lab --dry-run`, пересборка `bin/display-inspector`, `smoke-run.sh`).
