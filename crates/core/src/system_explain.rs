//! Unified, UI-independent RU/EN contextual explanation registry for system & display diagnostics.
//!
//! Serves as the single source of truth (DRY) for:
//! - GUI Tab 2 ("System & Display", Task 039);
//! - CLI `--system-info` and future `doctor` (Task 021);
//! - diagnostic bug-report bundles (Task 017).
//!
//! Every function produces concise, practical, value-aware explanations without panicking
//! or pulling in UI dependencies (ADR-001).

use crate::i18n::Language;
use crate::system_info::{
    AuthFileCandidate, DisplayProcessInfo, DisplayProcessRole, DisplaySocketInfo,
    DisplaySocketKind, FramebufferInfo, GpuAdapterInfo, LibraryProbeInfo, MonitorConnectorInfo,
    SourceAccessStatus,
};

/// Returns a value-aware explanation for an Operating System & Platform field.
#[must_use]
pub fn explain_os_field(key: &str, value: Option<&str>, lang: Language) -> String {
    let val = value.unwrap_or("").trim();
    let val_lc = val.to_ascii_lowercase();
    match key {
        "distro" => {
            if val_lc.contains("astra") {
                match lang {
                    Language::Ru => "Astra Linux: проверьте совместимость glibc (1.7 ≤ 2.28), PARSEC и ЗПС (digsig) при запуске бинарника.".to_owned(),
                    Language::En => "Astra Linux: check glibc ABI compatibility (1.7 <= 2.28), PARSEC, and digsig policies when running the binary.".to_owned(),
                }
            } else if val_lc.contains("ubuntu") {
                match lang {
                    Language::Ru => "Ubuntu: в 24.04/26.04 часто используется Wayland + XWayland on-demand; часть приложений работает нативно в Wayland.".to_owned(),
                    Language::En => "Ubuntu: 24.04/26.04 commonly run Wayland + XWayland on-demand; some apps may run natively under Wayland.".to_owned(),
                }
            } else {
                match lang {
                    Language::Ru => "Определяет дистрибутив Linux из /etc/os-release и ожидаемое поведение графического стека и системных политик.".to_owned(),
                    Language::En => "Identifies the Linux distribution from /etc/os-release, indicating expected display stack and policy defaults.".to_owned(),
                }
            }
        }
        "version" => match lang {
            Language::Ru => "Версия релиза дистрибутива; помогает сопоставить версии Xorg, композитора и драйверов GPU.".to_owned(),
            Language::En => "Distribution release version; helps correlate Xorg, compositor, and GPU driver versions.".to_owned(),
        },
        "astra_version" => match lang {
            Language::Ru => "Точный релиз Astra Linux (/etc/astra_version): определяет ABI glibc (1.7 → 2.28, 1.8 → 2.36) и режим защиты.".to_owned(),
            Language::En => "Exact Astra Linux release (/etc/astra_version): defines glibc ABI (1.7 -> 2.28, 1.8 -> 2.36) and security defaults.".to_owned(),
        },
        "kernel_release" => match lang {
            Language::Ru => "Активное ядро Linux: предоставляет /proc, DRM/KMS, dma-buf и fdinfo для диагностики процессов и GPU.".to_owned(),
            Language::En => "Active Linux kernel release: provides /proc, DRM/KMS, dma-buf, and fdinfo interfaces for process and GPU inspection.".to_owned(),
        },
        "kernel_version" => match lang {
            Language::Ru => "Полная строка сборки ядра и компилятора; полезна при расследовании багов драйверов DRM/KMS.".to_owned(),
            Language::En => "Full kernel build and compiler metadata; useful when diagnosing DRM/KMS driver quirks.".to_owned(),
        },
        "arch" => {
            if val_lc.contains("x86_64") || val_lc.contains("amd64") {
                match lang {
                    Language::Ru => "Архитектура amd64 (x86_64): стандартная сборка универсального бинарника и .deb пакета.".to_owned(),
                    Language::En => "amd64 (x86_64) architecture: primary target for the universal binary and .deb package.".to_owned(),
                }
            } else if val_lc.contains("aarch64") || val_lc.contains("arm64") {
                match lang {
                    Language::Ru => "Архитектура arm64 (например, Байкал-М): требуется соответствующая сборка; ядро поддерживает pure-Rust инспекцию.".to_owned(),
                    Language::En => "arm64 architecture (e.g. Baikal-M): requires a matching build; pure-Rust inspection remains portable.".to_owned(),
                }
            } else if val_lc.contains("e2k") {
                match lang {
                    Language::Ru => "Архитектура e2k (Эльбрус): pure-Rust ядро X11 и /proc не требует нативных libX11/libxcb.".to_owned(),
                    Language::En => "e2k (Elbrus) architecture: pure-Rust X11 and /proc core avoids hard libX11/libxcb linkage.".to_owned(),
                }
            } else {
                match lang {
                    Language::Ru => "Аппаратная архитектура процессора, под которую скомпилирован данный бинарник.".to_owned(),
                    Language::En => "CPU hardware architecture this binary was compiled for.".to_owned(),
                }
            }
        }
        "glibc" => match lang {
            Language::Ru => "Версия системной glibc: универсальный .deb собирается с ABI ≤ 2.28 для запуска и на Astra 1.7, и на новых Ubuntu.".to_owned(),
            Language::En => "System glibc version: universal .deb targets ABI <= 2.28 to run on both Astra 1.7 and newer Ubuntu releases.".to_owned(),
        },
        "init" => match lang {
            Language::Ru => "Процесс инициализации (PID 1, обычно systemd): управляет пользовательскими графическими сессиями и службами DM.".to_owned(),
            Language::En => "Init process (PID 1, typically systemd): manages graphical user sessions and display manager services.".to_owned(),
        },
        "hostname" => match lang {
            Language::Ru => "Сетевое имя хоста; используется в записях авторизации XAUTHORITY (FamilyLocal) и баг-репортах.".to_owned(),
            Language::En => "Local hostname; referenced by XAUTHORITY FamilyLocal entries and diagnostic reports.".to_owned(),
        },
        "uptime" => match lang {
            Language::Ru => "Время работы системы с загрузки; помогает оценить длительность накопления утечек серверных ресурсов.".to_owned(),
            Language::En => "Time elapsed since boot; helps contextualize long-running display server resource accumulation.".to_owned(),
        },
        "virtualization" => {
            if !val.is_empty() && val_lc != "none" && val != "—" {
                match lang {
                    Language::Ru => format!("Обнаружена ВМ ({val}): возможен программный OpenGL (llvmpipe) и виртуальный GPU (virtio_gpu/qxl/vmwgfx)."),
                    Language::En => format!("VM detected ({val}): expect possible software OpenGL (llvmpipe) and virtual GPUs (virtio_gpu/qxl/vmwgfx)."),
                }
            } else {
                match lang {
                    Language::Ru => "Физическое оборудование (признаков гипервизора не найдено): используется аппаратный GPU и прямой DRM/KMS.".to_owned(),
                    Language::En => "Bare-metal host (no hypervisor hint): direct hardware GPU and DRM/KMS output expected.".to_owned(),
                }
            }
        }
        "container" => {
            if !val.is_empty() && val_lc != "none" && val != "—" {
                match lang {
                    Language::Ru => format!("Контейнер ({val}): возможна изоляция PID, /proc и сокетов /tmp/.X11-unix от хоста."),
                    Language::En => format!("Container ({val}): PID namespace, /proc, and /tmp/.X11-unix sockets may be isolated from the host."),
                }
            } else {
                match lang {
                    Language::Ru => "Запуск вне контейнера: доступен полный обзор процессов и сокетов текущего хоста.".to_owned(),
                    Language::En => "Running outside a container: full view of host processes and sockets (subject to user permissions).".to_owned(),
                }
            }
        }
        _ => match lang {
            Language::Ru => "Системный параметр платформы и окружения запуска.".to_owned(),
            Language::En => "Operating system and runtime platform attribute.".to_owned(),
        },
    }
}

/// Returns a value-aware explanation for a User, Security & Remote Context field.
#[must_use]
pub fn explain_security_field(key: &str, value: Option<&str>, lang: Language) -> String {
    let val = value.unwrap_or("").trim();
    let val_lc = val.to_ascii_lowercase();
    match key {
        "uid_gid" => {
            if val.starts_with("0 /") || val == "0" {
                match lang {
                    Language::Ru => "Запуск от root (UID 0): доступны чужие /proc и сокеты; для обычной работы root не требуется.".to_owned(),
                    Language::En => "Running as root (UID 0): grants access to other users' /proc and sockets; not required for normal use.".to_owned(),
                }
            } else {
                match lang {
                    Language::Ru => "Непривилегированный пользователь: утилита работает без root, видя свои процессы и разрешённые сокеты.".to_owned(),
                    Language::En => "Unprivileged user: the inspector runs without root, viewing accessible processes and sockets.".to_owned(),
                }
            }
        }
        "username" => match lang {
            Language::Ru => "Текущая учётная запись; определяет владельца X11-сокетов, XAUTHORITY и файлов конфигурации.".to_owned(),
            Language::En => "Active user account; determines ownership of X11 sockets, XAUTHORITY cookies, and user configs.".to_owned(),
        },
        "home" => match lang {
            Language::Ru => "Домашний каталог пользователя: здесь ищется ~/.Xauthority и сохраняются пользовательские файлы экспорта.".to_owned(),
            Language::En => "User home directory: checked for ~/.Xauthority and used as default context for exports.".to_owned(),
        },
        "xdg_runtime_dir" => match lang {
            Language::Ru => "Каталог времени выполнения (обычно /run/user/<UID>): хранит сокеты Wayland и временные файлы авторизации Mutter/KDE.".to_owned(),
            Language::En => "Runtime directory (typically /run/user/<UID>): stores Wayland sockets and Mutter/KDE auth files.".to_owned(),
        },
        "proc_hidepid" => {
            if val_lc.contains('2') || val_lc.contains("invisible") {
                match lang {
                    Language::Ru => "Включён hidepid=2: процессы других пользователей скрыты в /proc, что может скрывать PID дисплейного сервера.".to_owned(),
                    Language::En => "hidepid=2 is active: other users' processes are hidden in /proc, which may mask the display server PID.".to_owned(),
                }
            } else if val_lc.contains('1') || val_lc.contains("noaccess") {
                match lang {
                    Language::Ru => "Включён hidepid=1: метаданные чужих процессов ограничены в /proc.".to_owned(),
                    Language::En => "hidepid=1 is active: metadata of other users' processes is restricted in /proc.".to_owned(),
                }
            } else {
                match lang {
                    Language::Ru => "Политика видимости /proc: определяет, видны ли PID и cmdline процессов других пользователей.".to_owned(),
                    Language::En => "/proc visibility policy: controls whether other users' PIDs and command lines are readable.".to_owned(),
                }
            }
        }
        "parsec" => {
            if val_lc.contains("not detected") || val.is_empty() {
                match lang {
                    Language::Ru => "Astra PARSEC не обнаружен: стандартное дискреционное разграничение прав Linux (DAC).".to_owned(),
                    Language::En => "Astra PARSEC not detected: standard Linux discretionary access control (DAC) applies.".to_owned(),
                }
            } else {
                match lang {
                    Language::Ru => "Активен Astra PARSEC (МРД/МКЦ): мандатные метки могут ограничивать доступ к /proc и чужим сокетам X11.".to_owned(),
                    Language::En => "Astra PARSEC (MAC/MIC) detected: mandatory labels may restrict access to /proc and X11 sockets.".to_owned(),
                }
            }
        }
        "digsig" => {
            if val_lc.contains("present") {
                match lang {
                    Language::Ru => "Каталог Astra ЗПС (digsig) найден: неподписанные исполняемые файлы могут блокироваться политикой системы.".to_owned(),
                    Language::En => "Astra digsig directory present: unsigned binaries may be blocked by closed software environment policy.".to_owned(),
                }
            } else {
                match lang {
                    Language::Ru => "Каталог Astra ЗПС (digsig) отсутствует: ограничений подписи бинарников Astra нет.".to_owned(),
                    Language::En => "Astra digsig directory absent: Astra binary signature enforcement is not active.".to_owned(),
                }
            }
        }
        "apparmor" => {
            if val_lc == "enabled" {
                match lang {
                    Language::Ru => "AppArmor включён: профили могут ограничивать чтение /proc/<pid>, XAUTHORITY и сокетов.".to_owned(),
                    Language::En => "AppArmor enabled: active profiles may restrict reading /proc/<pid>, XAUTHORITY, or sockets.".to_owned(),
                }
            } else {
                match lang {
                    Language::Ru => "Модуль обязательного контроля доступа AppArmor отключён или недоступен.".to_owned(),
                    Language::En => "AppArmor mandatory access control is disabled or unavailable.".to_owned(),
                }
            }
        }
        "apparmor_profile" => match lang {
            Language::Ru => "Текущий профиль AppArmor процесса display-inspector (unconfined = без дополнительных ограничений).".to_owned(),
            Language::En => "Current AppArmor profile applied to display-inspector (unconfined = no extra restrictions).".to_owned(),
        },
        "selinux" => match lang {
            Language::Ru => "Режим SELinux (enforcing/permissive/disabled): влияет на доступ к сокетам, /dev/dri и /proc.".to_owned(),
            Language::En => "SELinux mode (enforcing/permissive/disabled): affects access to sockets, /dev/dri, and /proc.".to_owned(),
        },
        "remote_session" => {
            if !val.is_empty() && val != "—" {
                match lang {
                    Language::Ru => format!("Удалённая сессия ({val}): GUI может работать через программный GL или X11-проброс; CLI-режим надёжнее."),
                    Language::En => format!("Remote session ({val}): GUI may use software GL or X11 forwarding; CLI mode is often faster."),
                }
            } else {
                match lang {
                    Language::Ru => "Локальная графическая или консольная сессия (признаков SSH/RDP/VNC не обнаружено).".to_owned(),
                    Language::En => "Local graphical or console session (no SSH/RDP/VNC markers detected).".to_owned(),
                }
            }
        }
        "term" => match lang {
            Language::Ru => "Тип терминала (TERM): определяет поддержку цветов и псевдографики в интерактивном TUI-режиме.".to_owned(),
            Language::En => "Terminal type (TERM): governs color and box-drawing support in interactive TUI mode.".to_owned(),
        },
        _ => match lang {
            Language::Ru => "Параметр контекста безопасности и прав доступа текущей сессии.".to_owned(),
            Language::En => "Security and access-control context parameter for the current session.".to_owned(),
        },
    }
}

/// Returns a value-aware explanation for a graphical session / toolkit environment variable.
#[must_use]
pub fn explain_display_env(key: &str, value: Option<&str>, lang: Language) -> String {
    let val = value.unwrap_or("").trim();
    let val_lc = val.to_ascii_lowercase();
    match key {
        "XDG_SESSION_TYPE" => match val_lc.as_str() {
            "wayland" => match lang {
                Language::Ru => "Сессия Wayland: окна рисует композитор; инспекция X11 видит XWayland-клиентов, нативные Wayland — через /proc и fdinfo.".to_owned(),
                Language::En => "Wayland session: compositor owns display output; X11 inspection sees XWayland clients, native Wayland uses /proc and fdinfo.".to_owned(),
            },
            "x11" => match lang {
                Language::Ru => "Классическая сессия X11/Xorg: все оконные клиенты видны напрямую через протокол XRes.".to_owned(),
                Language::En => "Classic X11/Xorg session: all GUI clients are directly visible through the XRes protocol.".to_owned(),
            },
            "tty" => match lang {
                Language::Ru => "Текстовая консоль (TTY): графический сервер не привязан к этой сессии; используйте --display или CLI-режим.".to_owned(),
                Language::En => "Text console (TTY): no graphical server is attached to this session; use --display or CLI mode.".to_owned(),
            },
            _ => match lang {
                Language::Ru => "Тип графической сессии (wayland, x11 или tty).".to_owned(),
                Language::En => "Graphical session type (wayland, x11, or tty).".to_owned(),
            },
        },
        "XDG_CURRENT_DESKTOP" => match lang {
            Language::Ru => "Текущая среда рабочего стола (GNOME, KDE, Fly, XFCE): подсказывает, какой композитор и менеджер окон активны.".to_owned(),
            Language::En => "Active desktop environment (GNOME, KDE, Fly, XFCE): hints which compositor and WM are running.".to_owned(),
        },
        "DESKTOP_SESSION" => match lang {
            Language::Ru => "Имя выбранной сессии в менеджере входа (GDM/SDDM/Fly-DM).".to_owned(),
            Language::En => "Session name selected at the display manager login screen (GDM/SDDM/Fly-DM).".to_owned(),
        },
        "DISPLAY" => match lang {
            Language::Ru => "Адрес X11/XWayland сервера (например, :0 или :1), к которому подключаются X11-приложения и инспектор.".to_owned(),
            Language::En => "X11/XWayland display address (e.g. :0 or :1) used by X11 clients and this inspector.".to_owned(),
        },
        "WAYLAND_DISPLAY" => match lang {
            Language::Ru => "Имя сокета Wayland-композитора внутри XDG_RUNTIME_DIR (обычно wayland-0).".to_owned(),
            Language::En => "Wayland compositor socket name inside XDG_RUNTIME_DIR (typically wayland-0).".to_owned(),
        },
        "XAUTHORITY" => match lang {
            Language::Ru => "Путь к файлу MIT-MAGIC-COOKIE для авторизации в X11/XWayland. Содержимое куки никогда не отображается.".to_owned(),
            Language::En => "Path to the MIT-MAGIC-COOKIE file for X11/XWayland authentication. Cookie contents are always masked.".to_owned(),
        },
        "XDG_SEAT" => match lang {
            Language::Ru => "Идентификатор рабочего места (обычно seat0): связывает клавиатуру, мышь и мониторы с сессией.".to_owned(),
            Language::En => "Seat identifier (typically seat0): binds keyboards, mice, and displays to this session.".to_owned(),
        },
        "XDG_VTNR" => match lang {
            Language::Ru => "Номер виртуального терминала (VT), на котором работает графическая сессия.".to_owned(),
            Language::En => "Virtual terminal (VT) number hosting the graphical session.".to_owned(),
        },
        "QT_QPA_PLATFORM" => match lang {
            Language::Ru => "Переопределение графического бэкенда Qt (xcb = X11/XWayland, wayland = нативный Wayland, offscreen = без экрана).".to_owned(),
            Language::En => "Overrides the Qt platform backend (xcb = X11/XWayland, wayland = native Wayland, offscreen = headless).".to_owned(),
        },
        "GDK_BACKEND" => match lang {
            Language::Ru => "Переопределение бэкенда GTK/GDK (x11 или wayland): влияет на то, где видны окна GTK-приложений.".to_owned(),
            Language::En => "Overrides the GTK/GDK backend (x11 or wayland): controls where GTK windows appear.".to_owned(),
        },
        "SDL_VIDEODRIVER" => match lang {
            Language::Ru => "Выбор видеодрайвера SDL (x11, wayland, kmsdrm, dummy) для игр и мультимедиа.".to_owned(),
            Language::En => "Selects the SDL video driver (x11, wayland, kmsdrm, dummy) for games and multimedia apps.".to_owned(),
        },
        "MOZ_ENABLE_WAYLAND" => match lang {
            Language::Ru => "Принудительно включает нативный Wayland-бэкенд в Firefox/Thunderbird (1 = Wayland, 0 = XWayland).".to_owned(),
            Language::En => "Forces native Wayland backend in Firefox/Thunderbird (1 = Wayland, 0 = XWayland).".to_owned(),
        },
        "ELECTRON_OZONE_PLATFORM_HINT" => match lang {
            Language::Ru => "Подсказка бэкенда Ozone для Electron/Chromium (auto, wayland или x11).".to_owned(),
            Language::En => "Ozone backend hint for Electron/Chromium apps (auto, wayland, or x11).".to_owned(),
        },
        "LIBGL_ALWAYS_SOFTWARE" => match lang {
            Language::Ru => "Принуждает OpenGL к программному рендеру (llvmpipe/softpipe) вместо аппаратного GPU.".to_owned(),
            Language::En => "Forces OpenGL onto software rendering (llvmpipe/softpipe) instead of hardware GPU acceleration.".to_owned(),
        },
        _ => match lang {
            Language::Ru => "Переменная окружения графического стека или тулкита, влияющая на выбор бэкенда рендера.".to_owned(),
            Language::En => "Display stack or UI toolkit environment variable influencing backend selection.".to_owned(),
        },
    }
}

/// Returns a role- and process-aware explanation for a graphics-stack process.
#[must_use]
pub fn explain_display_process(proc_info: &DisplayProcessInfo, lang: Language) -> String {
    let comm_lc = proc_info.comm.to_ascii_lowercase();
    if comm_lc.contains("xwayland") {
        return match lang {
            Language::Ru => "Сервер совместимости XWayland: транслирует окна X11-приложений в Wayland-композитор и обслуживает запросы XRes.".to_owned(),
            Language::En => "XWayland compatibility server: bridges X11 apps into the Wayland compositor and serves XRes queries.".to_owned(),
        };
    }
    if comm_lc.contains("xvfb") {
        return match lang {
            Language::Ru => "Виртуальный X11-сервер Xvfb: рисует в памяти без физического монитора (удобно для CI и автотестов).".to_owned(),
            Language::En => "Virtual X11 server (Xvfb): renders into memory with no physical monitor (ideal for CI and tests).".to_owned(),
        };
    }
    if comm_lc.contains("xvnc") || comm_lc.contains("vnc") {
        return match lang {
            Language::Ru => {
                "Сервер VNC (удалённый рабочий стол): экспортирует виртуальный X11-дисплей по сети."
                    .to_owned()
            }
            Language::En => {
                "VNC remote display server: exposes a virtual X11 desktop over the network."
                    .to_owned()
            }
        };
    }
    if comm_lc.contains("xrdp") {
        return match lang {
            Language::Ru => {
                "Сервер RDP (xrdp): обслуживает удалённую Windows/RDP графическую сессию."
                    .to_owned()
            }
            Language::En => {
                "RDP server (xrdp): hosts remote desktop graphical sessions over RDP.".to_owned()
            }
        };
    }
    match proc_info.role {
        DisplayProcessRole::DisplayServer => match lang {
            Language::Ru => "Основной оконный сервер X11/Xorg: хранит все ресурсы (Pixmap/Cursor/Window/GC) клиентов и выводит кадр через DRM/KMS.".to_owned(),
            Language::En => "Primary X11/Xorg display server: owns client resources (Pixmap/Cursor/Window/GC) and drives DRM/KMS output.".to_owned(),
        },
        DisplayProcessRole::WaylandCompositor => match lang {
            Language::Ru => "Композитор Wayland: напрямую управляет окнами, буферами DMA-BUF и выводом на мониторы.".to_owned(),
            Language::En => "Wayland compositor: directly manages windows, DMA-BUF buffers, and monitor scanout.".to_owned(),
        },
        DisplayProcessRole::WindowManager => match lang {
            Language::Ru => "Оконный менеджер (WM): рисует рамки и управляет фокусом; может удерживать прокси-ссылки на ресурсы клиентов.".to_owned(),
            Language::En => "Window manager (WM): handles decorations and focus; may hold proxy references to client resources.".to_owned(),
        },
        DisplayProcessRole::DisplayManager => match lang {
            Language::Ru => "Менеджер входа (DM): запускает экран авторизации и поднимает пользовательскую графическую сессию.".to_owned(),
            Language::En => "Display manager (DM): runs the login greeter and launches user graphical sessions.".to_owned(),
        },
        DisplayProcessRole::RemoteDisplayServer => match lang {
            Language::Ru => "Удалённый или виртуальный дисплейный сервер: работает без прямого физического монитора.".to_owned(),
            Language::En => "Remote or virtual display server operating without a direct physical monitor.".to_owned(),
        },
    }
}

/// Returns a kind- and access-aware explanation for a display server socket.
#[must_use]
pub fn explain_display_socket(sock: &DisplaySocketInfo, lang: Language) -> String {
    let kind_desc = match (lang, sock.kind) {
        (Language::Ru, DisplaySocketKind::X11Filesystem) => {
            "Локальный UNIX-сокет X11/XWayland в /tmp/.X11-unix для подключения клиентов и XRes."
        }
        (Language::En, DisplaySocketKind::X11Filesystem) => {
            "Filesystem UNIX socket for X11/XWayland clients and XRes queries under /tmp/.X11-unix."
        }
        (Language::Ru, DisplaySocketKind::X11Abstract) => {
            "Абстрактный UNIX-сокет X11 (в пространстве имён ядра, без файла на диске)."
        }
        (Language::En, DisplaySocketKind::X11Abstract) => {
            "Abstract UNIX socket for X11 (lives in the kernel namespace with no filesystem inode)."
        }
        (Language::Ru, DisplaySocketKind::Wayland) => {
            "Сокет Wayland-композитора для нативных Wayland-приложений (не X11)."
        }
        (Language::En, DisplaySocketKind::Wayland) => {
            "Wayland compositor socket used by native Wayland clients (not X11)."
        }
    };
    let access_desc = match (lang, sock.accessible) {
        (Language::Ru, true) => " Доступен текущему пользователю.",
        (Language::En, true) => " Accessible to the current user.",
        (Language::Ru, false) => " Нет прав доступа (проверьте владельца/PARSEC).",
        (Language::En, false) => " Permission denied (check owner/PARSEC labels).",
    };
    format!("{kind_desc}{access_desc}")
}

/// Returns a status-aware explanation for an `XAUTHORITY` candidate file.
#[must_use]
pub fn explain_auth_candidate(auth: &AuthFileCandidate, lang: Language) -> String {
    let base = match lang {
        Language::Ru => "Файл авторизации X11 (MIT-MAGIC-COOKIE); содержимое куки всегда скрыто.",
        Language::En => {
            "X11 authorization file (MIT-MAGIC-COOKIE); cookie bytes are always masked."
        }
    };
    let status_note = explain_source_status(auth.status, lang);
    format!("{base} {status_note}")
}

/// Returns a driver-aware explanation for a DRM GPU adapter.
#[must_use]
pub fn explain_gpu_adapter(gpu: &GpuAdapterInfo, lang: Language) -> String {
    let drv = gpu.driver.as_deref().unwrap_or("").to_ascii_lowercase();
    let desc = if drv == "i915" || drv == "xe" {
        match lang {
            Language::Ru => "Драйвер Intel GPU (DRM/KMS): аппаратное ускорение и метрики GEM/DMA-BUF через fdinfo.",
            Language::En => "Intel GPU DRM/KMS driver: hardware acceleration with GEM/DMA-BUF accounting via fdinfo.",
        }
    } else if drv == "amdgpu" || drv == "radeon" {
        match lang {
            Language::Ru => {
                "Драйвер AMD GPU (DRM/KMS): аппаратный рендер с разделением VRAM и GTT памяти."
            }
            Language::En => {
                "AMD GPU DRM/KMS driver: hardware rendering with VRAM and GTT memory tracking."
            }
        }
    } else if drv == "nvidia" || drv == "nouveau" {
        match lang {
            Language::Ru => "Драйвер NVIDIA GPU: проприетарный nvidia или открытый nouveau (возможны особенности GBM/Wayland).",
            Language::En => "NVIDIA GPU driver: proprietary nvidia or open nouveau (note potential GBM/Wayland nuances).",
        }
    } else if drv == "virtio_gpu" || drv == "vmwgfx" || drv == "bochs" || drv == "qxl" {
        match lang {
            Language::Ru => "Виртуальный GPU гипервизора (ВМ): графика часто идёт через программный рендер или проброс хоста.",
            Language::En => "Virtual hypervisor GPU (VM): rendering often uses software GL or host passthrough.",
        }
    } else if drv == "v3d" || drv == "vc4" {
        match lang {
            Language::Ru => {
                "Встроенный ARM GPU (VideoCore): общий пул системной памяти для дисплея и 3D."
            }
            Language::En => {
                "Embedded ARM GPU (VideoCore): uses shared system memory for display and 3D."
            }
        }
    } else if drv.is_empty() {
        match lang {
            Language::Ru => {
                "DRM-адаптер без привязанного драйвера (проверьте модули ядра / nomodeset)."
            }
            Language::En => "DRM adapter with no bound driver (check kernel modules / nomodeset).",
        }
    } else {
        match lang {
            Language::Ru => "Видеоадаптер DRM/KMS: управляет буферами кадров, выводом на мониторы и рендер-нодами.",
            Language::En => "DRM/KMS graphics adapter managing framebuffers, scanout, and render nodes.",
        }
    };
    if let (Some(v), Some(d)) = (gpu.vendor_id.as_deref(), gpu.device_id.as_deref()) {
        match lang {
            Language::Ru => format!("{desc} Идентификатор PCI: {v}:{d}."),
            Language::En => format!("{desc} PCI ID: {v}:{d}."),
        }
    } else {
        desc.to_owned()
    }
}

/// Returns a status-, DPMS-, and EDID-aware explanation for a DRM monitor connector.
#[must_use]
pub fn explain_connector(conn: &MonitorConnectorInfo, lang: Language) -> String {
    let alias = conn.randr_alias();
    let connected = conn.status.eq_ignore_ascii_case("connected");
    let mut parts = Vec::with_capacity(4);
    if conn.name != alias {
        parts.push(match lang {
            Language::Ru => format!("DRM {} ↔ RandR {}.", conn.name, alias),
            Language::En => format!("DRM {} maps to RandR {}.", conn.name, alias),
        });
    }
    if connected {
        parts.push(match lang {
            Language::Ru => "Дисплей подключён и доступен для вывода.".to_owned(),
            Language::En => "Display is connected and available for scanout.".to_owned(),
        });
    } else {
        parts.push(match lang {
            Language::Ru => "Физически не подключён.".to_owned(),
            Language::En => "No display physically attached.".to_owned(),
        });
    }
    if let Some(ref dpms) = conn.dpms {
        let dpms_lc = dpms.to_ascii_lowercase();
        if dpms_lc == "off" || dpms_lc == "standby" || dpms_lc == "suspend" {
            parts.push(match lang {
                Language::Ru => format!("DPMS={dpms}: экран в энергосбережении."),
                Language::En => format!("DPMS={dpms}: monitor is in power-saving mode."),
            });
        }
    }
    match conn.edid_bytes {
        Some(0) => parts.push(match lang {
            Language::Ru => "EDID 0 B (типично для виртуального или headless-дисплея).".to_owned(),
            Language::En => "EDID 0 B (typical for virtual or headless displays).".to_owned(),
        }),
        Some(b) => parts.push(match lang {
            Language::Ru => format!("EDID {b} B: паспорт монитора прочитан."),
            Language::En => format!("EDID {b} B: monitor identity descriptor read."),
        }),
        None => {}
    }
    parts.join(" ")
}

/// Returns an explanation for a `/dev/dri` node (`card*` vs `renderD*`).
#[must_use]
pub fn explain_dri_node(node: &str, accessible: bool, lang: Language) -> String {
    let base = if node.contains("renderD") {
        match lang {
            Language::Ru => "Узел renderD*: непривилегированный рендер GPU/EGL/Vulkan и выделение DMA-BUF без управления экранами.",
            Language::En => "renderD* node: unprivileged GPU/EGL/Vulkan rendering and DMA-BUF allocation without modesetting.",
        }
    } else {
        match lang {
            Language::Ru => "Узел card*: интерфейс DRM/KMS для управления видеорежимами, мониторами и буферами кадров.",
            Language::En => "card* node: DRM/KMS interface for modesetting, monitor connectors, and framebuffers.",
        }
    };
    let perm = match (lang, accessible) {
        (Language::Ru, true) => " Доступ открыт.",
        (Language::En, true) => " Accessible.",
        (Language::Ru, false) => " Нет прав (проверьте группы video/render).",
        (Language::En, false) => " Permission denied (check video/render groups).",
    };
    format!("{base}{perm}")
}

/// Returns an explanation for a legacy `/dev/fb*` framebuffer device.
#[must_use]
pub fn explain_framebuffer(fb: &FramebufferInfo, lang: Language) -> String {
    let drv = fb.driver_name.as_deref().unwrap_or("generic");
    match lang {
        Language::Ru => format!("Резервный консольный фреймбуфер ядра (драйвер {drv}): используется в TTY, при загрузке и без DRM/KMS."),
        Language::En => format!("Legacy kernel console framebuffer (driver {drv}): used for TTY, early boot, or non-KMS fallback."),
    }
}

/// Returns an explanation for a font directory or Cyrillic font match item.
#[must_use]
pub fn explain_font_item(item: &str, is_dir: bool, count: Option<usize>, lang: Language) -> String {
    if is_dir {
        let n = count.unwrap_or(0);
        match lang {
            Language::Ru => format!("Системный каталог шрифтов ({n} файлов): используется для отображения кириллицы в GUI."),
            Language::En => format!("System font directory ({n} files): searched for Cyrillic glyph coverage in the GUI."),
        }
    } else if item.to_ascii_lowercase().contains("dejavu") {
        match lang {
            Language::Ru => "Шрифт с полной поддержкой кириллицы; DejaVuSansMono также встроен как fallback в бинарник.".to_owned(),
            Language::En => "Cyrillic-capable font; DejaVuSansMono is also bundled as an in-binary fallback.".to_owned(),
        }
    } else {
        match lang {
            Language::Ru => {
                "Найденный системный шрифт с поддержкой кириллицы для локализации интерфейса."
                    .to_owned()
            }
            Language::En => {
                "Discovered system font supporting Cyrillic glyphs for localized UI text."
                    .to_owned()
            }
        }
    }
}

/// Returns the purpose explanation plus `dlopen`-policy status for a GUI runtime library.
#[must_use]
pub fn explain_gui_library(lib: &LibraryProbeInfo, lang: Language) -> String {
    let status = match (lang, lib.found_path.is_some()) {
        (Language::Ru, true) => "Найдена — загружается только через dlopen в режиме --gui.",
        (Language::En, true) => "Found — loaded dynamically via dlopen only in --gui mode.",
        (Language::Ru, false) => "Не найдена — CLI/TUI работает без неё; --gui попробует fallback.",
        (Language::En, false) => "Missing — CLI/TUI works without it; --gui will try fallback.",
    };
    format!("{} {status}", lib.purpose(lang))
}

/// Returns a concise explanation of a [`SourceAccessStatus`].
#[must_use]
pub const fn explain_source_status(status: SourceAccessStatus, lang: Language) -> &'static str {
    match (lang, status) {
        (Language::Ru, SourceAccessStatus::Read) => "Успешно прочитано.",
        (Language::En, SourceAccessStatus::Read) => "Successfully read.",
        (Language::Ru, SourceAccessStatus::Found) => "Объект существует и доступен.",
        (Language::En, SourceAccessStatus::Found) => "Target exists and is reachable.",
        (Language::Ru, SourceAccessStatus::Missing) => "Файл или узел отсутствует в системе.",
        (Language::En, SourceAccessStatus::Missing) => "File or node does not exist on this host.",
        (Language::Ru, SourceAccessStatus::PermissionDenied) => {
            "Доступ запрещён правами Linux/PARSEC/LSM."
        }
        (Language::En, SourceAccessStatus::PermissionDenied) => {
            "Access denied by Linux/PARSEC/LSM permissions."
        }
        (Language::Ru, SourceAccessStatus::Empty) => "Источник пуст (0 байт).",
        (Language::En, SourceAccessStatus::Empty) => "Source is empty (0 bytes).",
        (Language::Ru, SourceAccessStatus::Unset) => "Переменная окружения не задана.",
        (Language::En, SourceAccessStatus::Unset) => "Environment variable is not set.",
        (Language::Ru, SourceAccessStatus::Error) => "Ошибка чтения источника.",
        (Language::En, SourceAccessStatus::Error) => "Failed to read this source.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_and_security_fields_return_non_empty_bilingual_explanations() {
        let os_keys = [
            ("distro", Some("Astra Linux SE 1.7")),
            ("distro", Some("Ubuntu 24.04.1 LTS")),
            ("version", Some("1.7")),
            ("astra_version", Some("1.7.5")),
            ("kernel_release", Some("6.1.0")),
            ("kernel_version", Some("#1 SMP")),
            ("arch", Some("x86_64")),
            ("arch", Some("aarch64")),
            ("arch", Some("e2k")),
            ("glibc", Some("2.28")),
            ("init", Some("systemd")),
            ("hostname", Some("workstation")),
            ("uptime", Some("2h 10m")),
            ("virtualization", Some("kvm")),
            ("virtualization", None),
            ("container", Some("docker")),
            ("container", None),
        ];
        for (k, v) in os_keys {
            assert!(!explain_os_field(k, v, Language::Ru).is_empty(), "{k}");
            assert!(!explain_os_field(k, v, Language::En).is_empty(), "{k}");
        }

        let sec_keys = [
            ("uid_gid", Some("1000 / 1000")),
            ("uid_gid", Some("0 / 0")),
            ("username", Some("user")),
            ("home", Some("/home/user")),
            ("xdg_runtime_dir", Some("/run/user/1000")),
            ("proc_hidepid", Some("2")),
            ("parsec", Some("detected")),
            ("parsec", Some("not detected")),
            ("digsig", Some("present")),
            ("apparmor", Some("enabled")),
            ("apparmor_profile", Some("unconfined")),
            ("selinux", Some("disabled")),
            ("remote_session", Some("SSH")),
            ("term", Some("xterm-256color")),
        ];
        for (k, v) in sec_keys {
            assert!(
                !explain_security_field(k, v, Language::Ru).is_empty(),
                "{k}"
            );
            assert!(
                !explain_security_field(k, v, Language::En).is_empty(),
                "{k}"
            );
        }
    }

    #[test]
    fn display_env_processes_and_sockets_cover_all_variants() {
        for key in [
            "XDG_SESSION_TYPE",
            "XDG_CURRENT_DESKTOP",
            "DESKTOP_SESSION",
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "XAUTHORITY",
            "XDG_SEAT",
            "XDG_VTNR",
            "QT_QPA_PLATFORM",
            "GDK_BACKEND",
            "SDL_VIDEODRIVER",
            "MOZ_ENABLE_WAYLAND",
            "ELECTRON_OZONE_PLATFORM_HINT",
            "LIBGL_ALWAYS_SOFTWARE",
            "CUSTOM_VAR",
        ] {
            for val in [None, Some("wayland"), Some("x11"), Some("tty")] {
                assert!(!explain_display_env(key, val, Language::Ru).is_empty());
                assert!(!explain_display_env(key, val, Language::En).is_empty());
            }
        }

        for role in [
            DisplayProcessRole::DisplayServer,
            DisplayProcessRole::WaylandCompositor,
            DisplayProcessRole::WindowManager,
            DisplayProcessRole::DisplayManager,
            DisplayProcessRole::RemoteDisplayServer,
        ] {
            let p = DisplayProcessInfo {
                pid: 123,
                role,
                comm: "Xwayland".to_owned(),
                cmdline: "Xwayland :0".to_owned(),
            };
            assert!(!explain_display_process(&p, Language::Ru).is_empty());
            assert!(!explain_display_process(&p, Language::En).is_empty());
        }

        for kind in [
            DisplaySocketKind::X11Filesystem,
            DisplaySocketKind::X11Abstract,
            DisplaySocketKind::Wayland,
        ] {
            for ok in [true, false] {
                let s = DisplaySocketInfo {
                    kind,
                    path: "/tmp/.X11-unix/X0".to_owned(),
                    accessible: ok,
                };
                assert!(!explain_display_socket(&s, Language::Ru).is_empty());
                assert!(!explain_display_socket(&s, Language::En).is_empty());
            }
        }
    }

    #[test]
    fn gpu_connector_dri_and_status_explanations_are_value_aware() {
        for drv in [
            Some("i915"),
            Some("amdgpu"),
            Some("virtio_gpu"),
            Some("nvidia"),
            Some("unknown_drv"),
            None,
        ] {
            let gpu = GpuAdapterInfo {
                card_name: "card0".to_owned(),
                driver: drv.map(str::to_owned),
                pci_id: Some("0000:00:02.0".to_owned()),
                vendor_id: Some("0x8086".to_owned()),
                device_id: Some("0x1234".to_owned()),
            };
            assert!(!explain_gpu_adapter(&gpu, Language::Ru).is_empty());
            assert!(!explain_gpu_adapter(&gpu, Language::En).is_empty());
        }

        let conn = MonitorConnectorInfo {
            name: "card1-HDMI-A-1".to_owned(),
            status: "connected".to_owned(),
            enabled: Some("enabled".to_owned()),
            dpms: Some("Off".to_owned()),
            preferred_mode: Some("1920x1080".to_owned()),
            mode_count: 1,
            edid_bytes: Some(0),
        };
        let ru = explain_connector(&conn, Language::Ru);
        let en = explain_connector(&conn, Language::En);
        assert!(ru.contains("HDMI-1") && ru.contains("EDID 0 B") && ru.contains("DPMS=Off"));
        assert!(en.contains("HDMI-1") && en.contains("EDID 0 B") && en.contains("DPMS=Off"));

        assert!(explain_dri_node("/dev/dri/card0", true, Language::En).contains("DRM/KMS"));
        assert!(explain_dri_node("/dev/dri/renderD128", false, Language::En).contains("DMA-BUF"));

        for status in [
            SourceAccessStatus::Read,
            SourceAccessStatus::Found,
            SourceAccessStatus::Missing,
            SourceAccessStatus::PermissionDenied,
            SourceAccessStatus::Empty,
            SourceAccessStatus::Unset,
            SourceAccessStatus::Error,
        ] {
            assert!(!explain_source_status(status, Language::Ru).is_empty());
            assert!(!explain_source_status(status, Language::En).is_empty());
        }
    }
}
