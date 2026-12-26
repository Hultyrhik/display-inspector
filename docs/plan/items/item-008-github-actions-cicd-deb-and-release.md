# Задача 008: [CI/CD / Упаковка] GitHub Actions: автоверсия `0.1+`, универсальный `.deb` (`glibc <= 2.28`, `-Zxz`), матрица ОС и атомарный Release

- **Приоритет:** Критический
- **Статус:** Finished
- **Зависимости:** `003`, `006`, `007`, `010`, `032`

## Цель
Построить надёжный, воспроизводимый и защищённый от полусобранных релизов CI/CD-конвейер на GitHub Actions, который при каждом `push` в основную ветку прогоняет полный набор проверок (включая E2E-тест утечек `demo-leak` под `Xvfb`), автоматически присваивает следующую версию **`0.1`, `0.2`, `0.3`, …, `0.10`, …** (инкрементируя **только минорный номер на `+1`**), собирает универсальный `.deb`-пакет, реально устанавливающийся и работающий на **Astra Linux 1.7, Astra Linux 1.8, Ubuntu 24.04 и Ubuntu 26.04**, формирует архив исходников с `SHA256SUMS` и атомарно публикует релиз в **GitHub Releases**.

## Требования

### 1. Чистая и идемпотентная схема версионирования (`0.1` → `0.2` → `0.3` …)
- Стартовая версия: **`0.1`** (Git-тег `v0.1`), далее строго `0.<N+1>` по максимальному существующему тегу `v0.<N>` (`v0.9` → `v0.10`).
- **Инжект версии без обратных коммитов в `main`:**
  - передавать вычисленную версию `0.<N>` при сборке через переменную окружения `DISPLAY_INSPECTOR_VERSION=0.<N>` и в `DEBIAN/control` (`Version: 0.<N>`), чтобы `display-inspector --version`, заголовок GUI, шапка экспортируемых `.txt` и `dpkg -s display-inspector` показывали **идентичную версию `0.<N>`** без создания лишних коммитов и бесконечных циклов CI!
- Настроить `concurrency` для сериализации релизных запусков при быстрых последовательных `push`, поддержку ручного перезапуска через `workflow_dispatch` и опциональную защиту от случайного релиза при аварийной правке с меткой `[skip release]` в сообщении коммита (по умолчанию релиз выпускается на каждый `push` в `main`).

### 2. Универсальный `.deb`-пакет с защитой от ловушек Astra Linux 1.7 (`glibc 2.28` и сжатие `xz`)
- **КРИТИЧЕСКОЕ ТРЕБОВАНИЕ №1 — Сжатие `xz` (`dpkg-deb --root-owner-group -Zxz`):**
  - современные Ubuntu 24.04 / 26.04 по умолчанию пакуют `.deb` алгоритмом `zstd` (`data.tar.zst`), который **не поддерживается `dpkg` 1.19 в Astra Linux 1.7**! Скрипт упаковки обязан явно указывать **`-Zxz`** и `--root-owner-group` (права `0:0` без `sudo`/`fakeroot`), а CI обязан проверять через `ar t *.deb`, что внутри архива лежат `control.tar.xz` и `data.tar.xz` (и падать при обнаружении `.zst`!).
- **КРИТИЧЕСКОЕ ТРЕБОВАНИЕ №2 — Автоматический гейт `GLIBC <= 2.28` и `DT_NEEDED`:**
  - сборка бинарника выполняется в совместимом окружении `glibc <= 2.28` (контейнер Debian 10 Buster / `cargo-zigbuild --target x86_64-unknown-linux-gnu.2.28` согласно ADR из `002`);
  - автоматический скрипт проверки ELF (`scripts/verify-binary-abi.sh`) в CI проверяет `objdump -T` / `readelf -V` и `readelf -d`: сборка **немедленно падает**, если обнаружен хотя бы один символ `GLIBC_2.29+` или запрещённая прямая зависимость `DT_NEEDED` от `libgtk` / `libX11` / `libwayland-client` / `libGL`!
- **Переносимость упаковки по архитектуре (`DEB_ARCH`):**
  - скрипт сборки `.deb` (`scripts/build-deb.sh`) автоматически определяет целевую архитектуру (`amd64`, `arm64`, `e2k` и др. через `dpkg --print-architecture` или переменную `DEB_ARCH`), чтобы пакет собирался одной командой `make deb` на любой платформе.
- **Полный состав `.deb`-пакета по стандартам Debian Policy:**
  - `/usr/bin/display-inspector` (`0755`, единый бинарник CLI + GUI);
  - `/usr/share/applications/display-inspector.desktop` (`0644`);
  - `/usr/share/icons/hicolor/scalable/apps/display-inspector.svg` (`0644`);
  - `/usr/share/metainfo/io.github.display_inspector.metainfo.xml` (`0644`);
  - `/usr/share/man/man1/display-inspector.1.gz` (`0644`, автосгенерированная `man`-страница из `006`);
  - автодополнения оболочек (`/usr/share/bash-completion/completions/display-inspector`, `zsh`, `fish`);
  - `/usr/share/doc/display-inspector/README.md`, `copyright` (`LICENSE`) и сжатый `changelog.Debian.gz`;
  - аккуратные поля `DEBIAN/control` (`Depends: libc6 (>= 2.28)` и `Recommends` для шрифтов/GL без жёстких пакетных имён, различающихся между Astra 1.7 и Ubuntu 26.04!, а также **строго без** optional debug-only альтернатив из задачи `030`: `xrestop`, `xtrace`, `drm-info`, `libdrm-tests`, `wayland-utils`, `wmctrl`, `xdotool`) + проверка пакета через `lintian` (или строгий скрипт структурной валидации).

### 3. Мульти-контейнерная матрица проверки установки на целевых ОС в CI
Перед публикацией релиза собранный `.deb` проходит автоматический smoke-тест `dpkg -i` + `display-inspector --version` + `display-inspector --help` в контейнерах, моделирующих все 4 целевые базы:
- `debian:10` (ABI-эквивалент **Astra Linux 1.7**: `glibc 2.28` + `dpkg 1.19` без `zstd`!);
- `debian:12` (ABI-эквивалент **Astra Linux 1.8**: `glibc 2.36`);
- `ubuntu:24.04` (**Ubuntu 24.04 LTS**: `glibc 2.39`);
- `ubuntu:26.04` / `ubuntu:rolling` (или текущий `ubuntu:devel` / `26.04` — **Ubuntu 26.04 LTS**: `glibc 2.40+`);
- плюс E2E-тест под `Xvfb`: запуск `display-inspector demo-leak --resource cursor --retain-after-exit` и проверка обнаружения утечки!

### 4. Воспроизводимый архив исходного кода и атомарная публикация Release
- Формирование чистого архива исходного кода `display-inspector-0.<N>-src.tar.gz` (`git archive --prefix=display-inspector-0.<N>/`) и файла `SHA256SUMS` (для `.deb` и `.tar.gz`).
- Разделение workflow:
  - `.github/workflows/ci.yml` (на `pull_request` и `push`): кэширование Cargo, `./scripts/check.sh`, E2E-тест `demo-leak` под `Xvfb`, тестовая сборка и ABI/xz-проверка `.deb`;
  - `.github/workflows/release.yml` (на `push` в `main`): **атомарная двухфазная публикация** — сначала создание релиза в статусе **`draft: true`**, загрузка всех артефактов (`display-inspector_0.<N>_amd64.deb`, `display-inspector-0.<N>-src.tar.gz`, `SHA256SUMS`), проверка их целостности и только затем публикация тега `v0.<N>` и перевод релиза в `draft: false` (пользователи никогда не увидят пустой или недозагруженный релиз!).
- Минимальные права токена (`permissions: contents: write` только на шаге публикации) и привязка версий GitHub Actions.

## Тестирование и критерии приёмки
- [x] Созданы и провалидированы `.github/workflows/ci.yml`, `.github/workflows/release.yml`, `scripts/next-version.sh`, `scripts/build-deb.sh`, `scripts/verify-binary-abi.sh`.
- [x] Автотесты `scripts/next-version.sh` подтверждают переходы: нет тегов → `0.1`, `v0.1` → `0.2`, `v0.9` → `0.10`, игнорирование посторонних тегов.
- [x] Локальные команды `make deb` и `make src-archive` собирают валидный `.deb` (со сжатием `xz`, man-страницей, completions, `.desktop`, `.svg`) и source-архив + `SHA256SUMS`.
- [x] Скрипт `scripts/verify-binary-abi.sh` проверяет `ar t` (только `.xz`), `DT_NEEDED` и максимальную версию `GLIBC`.
- [x] Все проверки `./scripts/check.sh` проходят без ошибок.

## Заметки по реализации и верификации
- `scripts/next-version.sh`: вычисляет следующую минорную версию строго по тегам `^v0\.([0-9]+)$` (`0.1` при отсутствии тегов, `v0.9` → `0.10`, игнорирует прочие теги); включает `--with-v`, `--tags-from-stdin` и `--self-test` (7/7 PASS, интегрирован в `scripts/check.sh`).
- `scripts/verify-binary-abi.sh`: проверяет `DT_NEEDED` (запрет прямых GUI/GL/X11/Wayland/DBus библиотек), потолок `GLIBC <= 2.28` (`objdump -T` + `readelf -V`, опция `--warn-glibc` для локальных dev-сборок), архив `ar t` (`debian-binary`, `control.tar.xz`, `data.tar.xz`, запрет `*.zst`), метаданные `DEBIAN/control` (`libc6 (>= 2.28)` и отсутствие optional debug-only утилит из задачи `030`) и полный состав `/usr/`.
- `scripts/build-deb.sh`: собирает `.deb` с `dpkg-deb --root-owner-group -Zxz --build`, нормализует права директорий (`0755`), генерирует `man`-страницу и автодополнения (`bash`/`zsh`/`fish`), добавляет `README.md`, DEP-5 `copyright` и `changelog.Debian.gz`; поддерживает `--version`, `--arch`, `--binary`, `--zigbuild`, `--warn-glibc`, `--lintian`.
- `Makefile`: реализованы цели `next-version`, `deb`, `src-archive`, `verify-abi`.
- `.github/workflows/ci.yml` и `.github/workflows/release.yml`: прогоняют качество/E2E под `Xvfb`, собирают релизный бинарник через `cargo-zigbuild` (`x86_64-unknown-linux-gnu.2.28`), проверяют установку в матрице `debian:10` / `debian:12` / `ubuntu:24.04` / `ubuntu:rolling`, и выполняют двухфазную атомарную публикацию (`draft: true` → загрузка 3 артефактов → проверка count → `draft: false --latest`) с поддержкой `[skip release]` и `concurrency`.
- Локальная верификация (2026-12-27): `scripts/next-version.sh --self-test` (7/7 PASS), `scripts/build-deb.sh --binary ./bin/display-inspector --warn-glibc` (`Archive OK: debian-binary control.tar.xz data.tar.xz`, `DT_NEEDED OK: libgcc_s.so.1 libm.so.6 libc.so.6 ld-linux-x86-64.so.2`, права `0755`/`0644`), `make src-archive` + `sha256sum -c SHA256SUMS` (OK), `desktop-file-validate` и `appstreamcli validate --no-net` (OK), `./scripts/check.sh --quality-only` (6/6 PASS, включая YAML-валидацию workflow и `shellcheck` для всех скриптов).
