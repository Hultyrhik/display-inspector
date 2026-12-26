# Задача 011: [Ядро / Мульти-сессии] Автообнаружение дисплеев и куки `XAUTHORITY` (Mutter/KDE/GDM/Fly, `/tmp/.X11-unix/*`, `--display`)

- **Приоритет:** Высокий
- **Статус:** Finished
- **Зависимости:** `004`, `006`, `007`
- **Блокирует / Связано:** развивает `ConnectionTarget` из `004` и используется в `017`, `020`, `021`

## Цель
Обеспечить бесшовную работу `display-inspector` на машинах с несколькими X-дисплеями, Wayland-сессиями и терминальными серверами (Astra Linux Fly / терминальные сессии, Ubuntu 24/26 GNOME Wayland + XWayland, KDE, `xrdp`, `Xvnc`, multi-seat): автоматическое обнаружение всех дисплеев, умный поиск легитимных файлов `XAUTHORITY` текущего пользователя и переключение между дисплеями на лету из CLI и GUI.

## Требования
1. **Умное автообнаружение дисплеев и `XAUTHORITY` в `core` (DRY):**
   - Сканирование:
     - файловых сокетов `/tmp/.X11-unix/X*` (включая двузначные номера `:10`, `:11` в `xrdp` и большие номера);
     - абстрактных UNIX-сокетов X11 в `/proc/net/unix` (`@/tmp/.X11-unix/X*`, часто используемых XWayland);
     - Wayland-сокетов `/run/user/$UID/wayland-*` (для полной картины активных графических сессий пользователя);
     - текущих переменных `DISPLAY` и `WAYLAND_DISPLAY` (включая распознавание проброшенного SSH-дисплея `localhost:10.0`).
   - **Автоматический резолвер `XAUTHORITY` (в рамках стандартных прав текущего пользователя, без обхода безопасности ОС):**
     - проверять по приоритету: явный `--xauthority <PATH>` → `$XAUTHORITY` → `~/.Xauthority` → **`/run/user/$UID/.mutter-Xwaylandauth.*`** (критично для GNOME Wayland на Ubuntu 24.04 и 26.04, где `~/.Xauthority` отсутствует!) → **`/run/user/$UID/xauth_*`** (KDE Plasma Wayland) → `/run/user/$UID/gdm/Xauthority` → пути LightDM / SDDM / **Fly DM** (Astra Linux) → безопасный поиск `XAUTHORITY` среди собственных процессов того же `UID` при подключении по SSH!
     - **правило безопасности:** никогда не выводить в логи/экран содержимое байтов `MIT-MAGIC-COOKIE-1` — только путь к файлу и статус (`readable`, `cookie matched for :0`, `permission denied`).
   - Для каждого найденного дисплея определять: номер (`:0`, `:10`), транспорт (`unix`, `abstract`, `ssh-tcp`), тип сервера (`Xorg`, `XWayland`, `XWayland (on-demand idle)`, `Xvnc`, `Xrdp`, `Xvfb`), владельца сокета (`UID`/имя) и статус доступности.
   - **Защита от ложного `XWayland on-demand` пробуждения при простом перечислении:** при вызове `--list-displays` проверять наличие живого процесса `Xwayland`/`Xorg` на сокете до выполнения полного рукопожатия X11, помечая спящие `on-demand` сокеты без лишнего запуска сервера (если не запрошено прямое подключение к нему).
2. **CLI-интерфейс:**
   - `--list-displays` — компактная таблица всех найденных X11 и Wayland дисплеев (`Display`, `Transport`, `Server Type`, `Owner`, `Auth / XAUTHORITY`, `Status / Hint`).
   - `-D <DISPLAY>` / `--display <DISPLAY>` и `--xauthority <PATH>` — подключение к конкретному дисплею (работает во всех режимах: TUI, `-a`, `--once`, `--gui`, `--debug`).
   - В интерактивном TUI: клавиша `D` открывает модальный селектор всех обнаруженных дисплеев с мгновенным переключением.
   - Явный баннер-предупреждение, если текущий `DISPLAY` проброшен через `ssh -X` (`localhost:10.0`), когда на самом хосте есть локальные дисплеи `:0` / `:10`!
3. **GUI-интерфейс:**
   - Выпадающий селектор дисплея на верхней панели с бейджами типа сервера (`Xorg`, `XWayland`, `Xrdp`, `Xvnc`) и индикатором статуса прав.
   - При смене дисплея: чистый сброс активного наблюдения (с предложением сохранить несохранённую историю, если она непуста!) и разовый снимок нового дисплея с сохранением правила ручного обновления списка.
4. **Документация:**
   - Обновить `README.md` описанием `--display`, `--list-displays`, `--xauthority` и автоматического поиска куки в Ubuntu 24/26 и Astra Linux.

## Критерии приёмки
- [x] Юнит-тесты парсинга `/tmp/.X11-unix/X*`, `/proc/net/unix`, путей `.mutter-Xwaylandauth.*` / `xauth_*`, бинарного формата `.Xauthority` (поиск записи для нужного номера дисплея без утечки секрета в `Debug`/`Display` трейты!).
- [x] Понятный `ErrorReport` при отсутствии прав доступа к чужому дисплею с точной подсказкой.
- [x] Переключение дисплея штатно работает в TUI и GUI.
- [x] Все проверки `./scripts/check.sh` проходят без ошибок.

## Итоги реализации и проверки
- Реализован модуль `crates/core/src/display_discovery.rs` (экспортирован в `crates/core/src/lib.rs`):
  - сканирование `/tmp/.X11-unix/X*` (включая двузначные `:10`, `:11`), абстрактных сокетов `/proc/net/unix`, Wayland-сокетов `/run/user/$UID/wayland-*` и `DISPLAY`/`WAYLAND_DISPLAY` (включая SSH-проброс `localhost:10.0`);
  - защита от пробуждения спящего `XWayland (on-demand idle)` при перечислении (сокеты не открываются до явного подключения);
  - приоритетный резолвер `XAUTHORITY` (`--xauthority` → `$XAUTHORITY` → `~/.Xauthority` → `.mutter-Xwaylandauth.*` → `xauth_*` → GDM → LightDM/Fly DM → `environ` собственных процессов того же UID);
  - обёртка `SecretCookie`, маскирующая байты `MIT-MAGIC-COOKIE-1` в `Debug`/`Display` (`[REDACTED]`), и `MAX_XAUTH_FIELD_BYTES = 4096`.
- `crates/core/src/backend.rs` переиспользует `read_matching_xauth_entry` и `resolve_xauthority_for_display` (DRY).
- В `SessionController` добавлен `replace_backend`.
- CLI/TUI: `--list-displays`, `--xauthority <PATH>`, баннер предупреждения для SSH-проброса при наличии локальных дисплеев, клавиша `D` (модальный селектор с мгновенным переключением через `run_tui_loop_with_switcher`).
- GUI: `WorkerCommand::SwitchDisplay` / `WorkerEvent::DisplaySwitched`, выпадающий список дисплеев на верхней панели с бейджами сервера и индикатором прав, диалог подтверждения при непустой истории (`Save & Switch` / `Switch without Saving` / `Cancel`).
- Обновлён `README.md`.
- `./scripts/check.sh`: **10/10 PASS** (fmt, clippy `-D warnings`, unit/E2E/headless tests, hygiene/links, desktop/appstream, shellcheck, build-latest, smoke-run, local-host matrix `PASS=3 SKIP=5 FAIL=0`).
