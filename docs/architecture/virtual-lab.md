# Виртуальный стенд ОС и оконных серверов (Docker / Podman Virtual Lab)

Документ отвечает на вопрос: **можно ли запускать Xorg и Wayland в виртуальном пространстве (в Docker / Podman) для локального тестирования недостающих ОС и оконных серверов?**

**Да — полностью в headless-режиме и без `--privileged` / физического GPU!**

---

## 1. Как запускаются виртуальные оконные серверы без физического монитора

| Оконный сервер | Технология запуска в контейнере | Нужен ли GPU / `--privileged`? | Что проверяет |
|---|---|---|---|
| `headless` (`0` дисплеев) | `env -u DISPLAY -u WAYLAND_DISPLAY` | Нет | SSH/серверный режим, `--system-info`, таймаут blackhole-сокета, чистые `ErrorReport` |
| `xvfb` | `Xvfb :50 -screen 0 800x600x24 -nolisten tcp -noreset` | Нет | Виртуальный X11 с `XRes` v1.2, `RENDER`, `SHM`, `RECORD`, `RandR`, `Composite` + все валидные/утекающие/невалидные приложения |
| `xorg-dummy` | `Xorg :51 -config /opt/virtual-lab/xorg-dummy.conf` (`Driver "dummy"`) | Нет (software dummy) | Настоящий бинарник `Xorg` с виртуальным дисплеем `1280x720` и `DontVTSwitch` |
| `xvnc` | `Xvnc :52 -SecurityTypes None -localhost` (`TigerVNC`) | Нет | Удалённый VNC X11-сервер с урезанным набором расширений |
| `wayland-weston` | `weston --backend=headless-backend.so --use-pixman --xwayland` | Нет (software `pixman`) | Настоящий Wayland-композитор + `XWayland` полностью без аппаратного GPU |

> **Альтернатива на базе `wlroots` (`labwc` / `cage` / `sway`):** аналогично поддерживается локальным скриптом `scripts/local-matrix.sh` через `WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1`.

---

## 2. Матрица целевых ОС (локально в контейнерах)

| Цель (`--os`) | Базовый образ | Моделируемая целевая ОС | `glibc` | Доступные серверы |
|---|---|---|---|---|
| `debian10` | `debian:10-slim` | **Astra Linux 1.7** (ABI-прокси) | `2.28` | `headless`, `xvfb`, `xorg-dummy`, `xvnc` |
| `debian12` | `debian:12-slim` | **Astra Linux 1.8** (ABI-прокси) | `2.36` | `headless`, `xvfb`, `xorg-dummy`, `xvnc`, `wayland-weston` (+ `XWayland`) |
| `ubuntu24` | `ubuntu:24.04` | **Ubuntu 24.04 LTS** | `2.39` | `headless`, `xvfb`, `xorg-dummy`, `xvnc`, `wayland-weston` (+ `XWayland`) |
| `ubuntu26` | `ubuntu:26.04` | **Ubuntu 26.04 LTS** | `2.40+` | `headless`, `xvfb`, `xorg-dummy`, `xvnc`, `wayland-weston` (+ `XWayland`) |

> **Примечание по `glibc`:** бинарник, собранный на современном хосте (например, Ubuntu 26.04 с `glibc 2.40+`), запустится на `ubuntu26`; для проверки на `debian10` (`glibc 2.28`) и `debian12` (`glibc 2.36`) передайте путь к совместимому бинарнику, собранному через `cargo-zigbuild --target x86_64-unknown-linux-gnu.2.28` (задача `008`), флагом `--binary <PATH>`.

---

## 3. Быстрые команды разработчика

```bash
# Оффлайн-проверка конфигурации стенда (запускается автоматически в pre-commit)
make virtual-lab-dry

# Полная матрица всех ОС и оконных серверов (Docker или rootless Podman)
make virtual-lab

# Только виртуальные X11-серверы (Xvfb + Xorg dummy + Xvnc)
make virtual-lab-x11

# Только headless Wayland + XWayland (Weston pixman)
make virtual-lab-wayland

# Точечный прогон одной ОС и одного сервера с сохранением отладочных логов
./scripts/virtual-lab.sh --os ubuntu24 --server wayland-weston --keep-logs ./vlab-logs --debug
```

---

## 4. Разделение ролей: `pre-commit` vs `virtual-lab` (KISS & скорость)

1. **На каждом `git commit` (`pre-commit` / `./scripts/check.sh`):**
   - `scripts/local-matrix.sh` за ~1–3 секунды автоматически проверяет **все комбинации, доступные непосредственно на локальном хосте** (0-display, битые `DISPLAY`/`XAUTHORITY`, blackhole-таймаут, текущая сессия хоста, `Xvfb` E2E со всеми валидными/утекающими/невалидными приложениями, `Xephyr`, `Xorg dummy`, `Xvnc`, локальный headless Wayland при наличии);
   - `scripts/virtual-lab.sh --dry-run` и `shellcheck` проверяют целостность всех `Dockerfile.*`, `xorg-dummy.conf` и `entrypoint-matrix.sh` без сети и демона.
2. **По запросу разработчика и в CI (`make virtual-lab`):**
   - `scripts/virtual-lab.sh` запускает полную матрицу недостающих ОС и оконных серверов внутри unprivileged контейнеров Docker / Podman.
