//! Lightweight type-safe localization (`EN` / `RU`).
//!
//! All user-facing strings across tasks `003`–`022` are registered in [`TextKey`]
//! so missing translations are caught at compile time by the exhaustive match in [`t`].

use std::env;

/// Supported interface languages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Language {
    #[default]
    En,
    Ru,
}

impl Language {
    /// Detects language from `LC_ALL`, `LC_MESSAGES`, and `LANG` in POSIX precedence order.
    #[must_use]
    pub fn detect() -> Self {
        let lc_all = env::var("LC_ALL").ok();
        let lc_messages = env::var("LC_MESSAGES").ok();
        let lang = env::var("LANG").ok();
        Self::from_env_values(lc_all.as_deref(), lc_messages.as_deref(), lang.as_deref())
    }

    /// Pure helper for resolving [`Language`] from raw locale environment values.
    #[must_use]
    pub fn from_env_values(
        lc_all: Option<&str>,
        lc_messages: Option<&str>,
        lang: Option<&str>,
    ) -> Self {
        let selected = [lc_all, lc_messages, lang]
            .into_iter()
            .flatten()
            .map(str::trim)
            .find(|v| !v.is_empty());

        match selected {
            Some(value) if is_russian_locale(value) => Self::Ru,
            _ => Self::En,
        }
    }

    /// Returns the ISO 639-1 lowercase language code (`"en"` or `"ru"`).
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Ru => "ru",
        }
    }
}

fn is_russian_locale(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() < 2 {
        return false;
    }
    let starts_ru = bytes[0].eq_ignore_ascii_case(&b'r') && bytes[1].eq_ignore_ascii_case(&b'u');
    if !starts_ru {
        return false;
    }
    if bytes.len() == 2 {
        return true;
    }
    matches!(bytes[2], b'_' | b'-' | b'.' | b'@')
}

/// Compile-time checked localization keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextKey {
    AppDescription,
    VersionLabel,
    ModeAppList,
    ModeAppWatch,
    ManualRefreshHint,
    DebugPanelTitle,

    ReportLabelSummary,
    ReportLabelCause,
    ReportLabelRemediation,
    ReportLabelDebug,

    ErrDisplayConnectSummary,
    ErrDisplayConnectCause,
    ErrDisplayConnectStep1,
    ErrDisplayConnectStep2,

    ErrAuthSummary,
    ErrAuthCause,
    ErrAuthStep1,
    ErrAuthStep2,

    ErrServerTimeoutSummary,
    ErrServerTimeoutCause,
    ErrServerTimeoutStep1,
    ErrServerTimeoutStep2,

    ErrMissingExtensionSummary,
    ErrMissingExtensionCause,
    ErrMissingExtensionStep1,
    ErrMissingExtensionStep2,

    ErrIoSummary,
    ErrIoCause,
    ErrIoStep1,
    ErrIoStep2,

    ErrConfigSummary,
    ErrConfigCause,
    ErrConfigStep1,
    ErrConfigStep2,

    ErrUnexpectedSummary,
    ErrUnexpectedCause,
    ErrUnexpectedStep1,
    ErrUnexpectedStep2,

    ErrUnexpectedProtocolSummary,
    ErrUnexpectedProtocolCause,
    ErrUnexpectedProtocolStep1,
    ErrUnexpectedProtocolStep2,

    CliScaffoldReady,
    GuiScaffoldReady,
    GuiFeatureDisabled,
    UsageHint,
}

/// Looks up a localized static string for the given [`Language`] and [`TextKey`].
#[must_use]
pub const fn t(lang: Language, key: TextKey) -> &'static str {
    match (lang, key) {
        (Language::En, TextKey::AppDescription) => {
            "Linux display server resource inspector and leak detector"
        }
        (Language::Ru, TextKey::AppDescription) => {
            "Инспектор ресурсов и детектор утечек оконных серверов Linux"
        }

        (Language::En, TextKey::VersionLabel) => "version",
        (Language::Ru, TextKey::VersionLabel) => "версия",

        (Language::En, TextKey::ModeAppList) => "Application list (manual refresh only)",
        (Language::Ru, TextKey::ModeAppList) => "Список приложений (только ручное обновление)",

        (Language::En, TextKey::ModeAppWatch) => "Application watch (1s monotonic refresh)",
        (Language::Ru, TextKey::ModeAppWatch) => "Наблюдение за приложением (обновление раз в 1 с)",

        (Language::En, TextKey::ManualRefreshHint) => "Press refresh to update the client list",
        (Language::Ru, TextKey::ManualRefreshHint) => "Нажмите обновить для запроса списка клиентов",

        (Language::En, TextKey::DebugPanelTitle) => "Debug Info",
        (Language::Ru, TextKey::DebugPanelTitle) => "Отладочная информация",

        (Language::En, TextKey::ReportLabelSummary) => "What happened",
        (Language::Ru, TextKey::ReportLabelSummary) => "Что произошло",

        (Language::En, TextKey::ReportLabelCause) => "Probable cause",
        (Language::Ru, TextKey::ReportLabelCause) => "Вероятная причина",

        (Language::En, TextKey::ReportLabelRemediation) => "How to fix",
        (Language::Ru, TextKey::ReportLabelRemediation) => "Как исправить",

        (Language::En, TextKey::ReportLabelDebug) => "Technical detail",
        (Language::Ru, TextKey::ReportLabelDebug) => "Техническая деталь",

        (Language::En, TextKey::ErrDisplayConnectSummary) => {
            "Failed to connect to the display server"
        }
        (Language::Ru, TextKey::ErrDisplayConnectSummary) => {
            "Не удалось подключиться к оконному серверу"
        }
        (Language::En, TextKey::ErrDisplayConnectCause) => {
            "No active X11/XWayland socket is available or the DISPLAY variable is invalid"
        }
        (Language::Ru, TextKey::ErrDisplayConnectCause) => {
            "Активный сокет X11/XWayland недоступен или переменная DISPLAY указана неверно"
        }
        (Language::En, TextKey::ErrDisplayConnectStep1) => {
            "Verify DISPLAY and check sockets under /tmp/.X11-unix/"
        }
        (Language::Ru, TextKey::ErrDisplayConnectStep1) => {
            "Проверьте переменную DISPLAY и наличие сокетов в /tmp/.X11-unix/"
        }
        (Language::En, TextKey::ErrDisplayConnectStep2) => {
            "On Wayland (Ubuntu 24/26), start an X11 app or use Xvfb for headless testing"
        }
        (Language::Ru, TextKey::ErrDisplayConnectStep2) => {
            "В среде Wayland (Ubuntu 24/26) запустите X11-приложение или используйте Xvfb"
        }

        (Language::En, TextKey::ErrAuthSummary) => "Display server authorization denied",
        (Language::Ru, TextKey::ErrAuthSummary) => "Отказ в авторизации оконного сервера",
        (Language::En, TextKey::ErrAuthCause) => {
            "Missing, expired, or unreadable XAUTHORITY cookie for the target display"
        }
        (Language::Ru, TextKey::ErrAuthCause) => {
            "Файл куки XAUTHORITY отсутствует, устарел или недоступен для чтения"
        }
        (Language::En, TextKey::ErrAuthStep1) => {
            "Check XAUTHORITY permissions and ensure it points to the active session cookie"
        }
        (Language::Ru, TextKey::ErrAuthStep1) => {
            "Проверьте права на XAUTHORITY и соответствие текущей сессии"
        }
        (Language::En, TextKey::ErrAuthStep2) => {
            "Avoid running as a different user without matching xauth credentials"
        }
        (Language::Ru, TextKey::ErrAuthStep2) => {
            "Запускайте утилиту от владельца графической сессии или передайте корректный XAUTHORITY"
        }

        (Language::En, TextKey::ErrServerTimeoutSummary) => {
            "Timed out waiting for a response from the display server"
        }
        (Language::Ru, TextKey::ErrServerTimeoutSummary) => {
            "Превышено время ожидания ответа от оконного сервера"
        }
        (Language::En, TextKey::ErrServerTimeoutCause) => {
            "The X server may be frozen, overloaded, or experiencing a GPU driver hang"
        }
        (Language::Ru, TextKey::ErrServerTimeoutCause) => {
            "X-сервер может быть зависшим, перегруженным или ждать восстановления драйвера GPU"
        }
        (Language::En, TextKey::ErrServerTimeoutStep1) => {
            "Retry after the session recovers or increase the socket timeout if over SSH/VPN"
        }
        (Language::Ru, TextKey::ErrServerTimeoutStep1) => {
            "Повторите запрос после восстановления сессии или увеличьте таймаут для SSH/VPN"
        }
        (Language::En, TextKey::ErrServerTimeoutStep2) => {
            "Existing in-memory monitoring history remains preserved for export"
        }
        (Language::Ru, TextKey::ErrServerTimeoutStep2) => {
            "Уже собранная история мониторинга сохранена в памяти и доступна для экспорта"
        }

        (Language::En, TextKey::ErrMissingExtensionSummary) => {
            "Required display server extension is not available"
        }
        (Language::Ru, TextKey::ErrMissingExtensionSummary) => {
            "Требуемое расширение оконного сервера недоступно"
        }
        (Language::En, TextKey::ErrMissingExtensionCause) => {
            "The target X server or XWayland version does not advertise this protocol extension"
        }
        (Language::Ru, TextKey::ErrMissingExtensionCause) => {
            "Текущая версия X-сервера или XWayland не поддерживает данное расширение протокола"
        }
        (Language::En, TextKey::ErrMissingExtensionStep1) => {
            "Check available extensions with xdpyinfo or the upcoming doctor command"
        }
        (Language::Ru, TextKey::ErrMissingExtensionStep1) => {
            "Проверьте список доступных расширений через xdpyinfo или команду doctor"
        }
        (Language::En, TextKey::ErrMissingExtensionStep2) => {
            "Use a reduced inspection mode or upgrade the X server / XWayland package"
        }
        (Language::Ru, TextKey::ErrMissingExtensionStep2) => {
            "Используйте базовый режим инспекции или обновите пакет X-сервера / XWayland"
        }

        (Language::En, TextKey::ErrIoSummary) => "Input/output or export operation failed",
        (Language::Ru, TextKey::ErrIoSummary) => "Ошибка ввода-вывода или экспорта файла",
        (Language::En, TextKey::ErrIoCause) => {
            "Insufficient permissions, missing parent directory, or insufficient disk space"
        }
        (Language::Ru, TextKey::ErrIoCause) => {
            "Недостаточно прав, отсутствует родительский каталог или закончилось место на диске"
        }
        (Language::En, TextKey::ErrIoStep1) => {
            "Check the target path permissions and available disk space"
        }
        (Language::Ru, TextKey::ErrIoStep1) => {
            "Проверьте права доступа к целевому пути и свободное место на диске"
        }
        (Language::En, TextKey::ErrIoStep2) => {
            "Choose another writable directory such as your home folder or /tmp"
        }
        (Language::Ru, TextKey::ErrIoStep2) => {
            "Укажите другой каталог с правом записи, например домашний каталог или /tmp"
        }

        (Language::En, TextKey::ErrConfigSummary) => "Invalid configuration or runtime option",
        (Language::Ru, TextKey::ErrConfigSummary) => {
            "Некорректная конфигурация или параметр запуска"
        }
        (Language::En, TextKey::ErrConfigCause) => {
            "A configuration value, CLI flag, or logger state is malformed or conflicts with current state"
        }
        (Language::Ru, TextKey::ErrConfigCause) => {
            "Параметр конфигурации, флаг CLI или состояние логгера заданы с ошибкой"
        }
        (Language::En, TextKey::ErrConfigStep1) => {
            "Review command-line arguments and configuration settings"
        }
        (Language::Ru, TextKey::ErrConfigStep1) => {
            "Проверьте аргументы командной строки и файл конфигурации"
        }
        (Language::En, TextKey::ErrConfigStep2) => {
            "Run with --help to inspect supported options"
        }
        (Language::Ru, TextKey::ErrConfigStep2) => {
            "Запустите с флагом --help, чтобы увидеть список поддерживаемых параметров"
        }

        (Language::En, TextKey::ErrUnexpectedSummary) => "An unexpected internal error occurred",
        (Language::Ru, TextKey::ErrUnexpectedSummary) => "Произошла непредвиденная внутренняя ошибка",
        (Language::En, TextKey::ErrUnexpectedCause) => {
            "An unhandled condition was reached while inspecting the environment"
        }
        (Language::Ru, TextKey::ErrUnexpectedCause) => {
            "Возникло нештатное состояние при анализе окружения"
        }
        (Language::En, TextKey::ErrUnexpectedStep1) => {
            "Re-run with --debug to capture detailed diagnostics in the Debug Info buffer"
        }
        (Language::Ru, TextKey::ErrUnexpectedStep1) => {
            "Повторите запуск с флагом --debug для записи подробной диагностики"
        }
        (Language::En, TextKey::ErrUnexpectedStep2) => {
            "Report the sanitized diagnostic output to the project issue tracker"
        }
        (Language::Ru, TextKey::ErrUnexpectedStep2) => {
            "Отправьте обезличенный диагностический отчёт в трекер задач проекта"
        }

        (Language::En, TextKey::ErrUnexpectedProtocolSummary) => {
            "Unexpected display server protocol state or reply"
        }
        (Language::Ru, TextKey::ErrUnexpectedProtocolSummary) => {
            "Неожиданный ответ или состояние протокола оконного сервера"
        }
        (Language::En, TextKey::ErrUnexpectedProtocolCause) => {
            "The X11 server, XWayland, or an extension returned an unknown error code or malformed reply"
        }
        (Language::Ru, TextKey::ErrUnexpectedProtocolCause) => {
            "X11-сервер, XWayland или расширение вернули неизвестный код ошибки или нестандартный ответ"
        }
        (Language::En, TextKey::ErrUnexpectedProtocolStep1) => {
            "Re-run with --debug to inspect the raw protocol context in Debug Info"
        }
        (Language::Ru, TextKey::ErrUnexpectedProtocolStep1) => {
            "Повторите запуск с --debug, чтобы изучить сырой контекст протокола в Debug Info"
        }
        (Language::En, TextKey::ErrUnexpectedProtocolStep2) => {
            "Check display server compatibility (Xorg/XWayland/Xvnc/xrdp) and report the diagnostic bundle"
        }
        (Language::Ru, TextKey::ErrUnexpectedProtocolStep2) => {
            "Проверьте совместимость оконного сервера (Xorg/XWayland/Xvnc/xrdp) и отправьте диагностический пакет"
        }

        (Language::En, TextKey::CliScaffoldReady) => {
            "display-inspector core scaffold is ready (collector and TUI arrive in tasks 004-006)."
        }
        (Language::Ru, TextKey::CliScaffoldReady) => {
            "Базовый каркас display-inspector готов (сборщик и TUI добавляются в задачах 004-006)."
        }
        (Language::En, TextKey::GuiScaffoldReady) => {
            "GUI mode scaffold is enabled (windowed egui/glow backend arrives in task 007)."
        }
        (Language::Ru, TextKey::GuiScaffoldReady) => {
            "Каркас режима GUI включён (оконный бэкенд egui/glow добавляется в задаче 007)."
        }
        (Language::En, TextKey::GuiFeatureDisabled) => {
            "This binary was built without the 'gui' feature (headless CLI build)."
        }
        (Language::Ru, TextKey::GuiFeatureDisabled) => {
            "Этот бинарник собран без feature 'gui' (headless CLI-сборка)."
        }
        (Language::En, TextKey::UsageHint) => {
            "Usage: display-inspector [--gui] [--system-info] [--debug] [--log-file <PATH>] [--version] [--help]"
        }
        (Language::Ru, TextKey::UsageHint) => {
            "Использование: display-inspector [--gui] [--system-info] [--debug] [--log-file <PATH>] [--version] [--help]"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_detection_respects_posix_precedence() {
        assert_eq!(
            Language::from_env_values(Some("C"), Some("ru_RU.UTF-8"), Some("ru_RU.UTF-8")),
            Language::En
        );
        assert_eq!(
            Language::from_env_values(Some("POSIX"), None, Some("ru_RU.UTF-8")),
            Language::En
        );
        assert_eq!(
            Language::from_env_values(None, Some("ru_RU.UTF-8"), Some("en_US.UTF-8")),
            Language::Ru
        );
        assert_eq!(
            Language::from_env_values(Some(""), Some(""), Some("ru_RU.UTF-8")),
            Language::Ru
        );
        assert_eq!(
            Language::from_env_values(None, None, Some("RU-ru")),
            Language::Ru
        );
        assert_eq!(
            Language::from_env_values(None, None, Some("ru")),
            Language::Ru
        );
        assert_eq!(
            Language::from_env_values(None, None, Some("russian")),
            Language::En
        );
        assert_eq!(Language::from_env_values(None, None, None), Language::En);
    }

    #[test]
    fn language_codes_match_expected_values() {
        assert_eq!(Language::En.code(), "en");
        assert_eq!(Language::Ru.code(), "ru");
    }

    #[test]
    fn all_core_keys_return_non_empty_strings() {
        let keys = [
            TextKey::AppDescription,
            TextKey::VersionLabel,
            TextKey::ModeAppList,
            TextKey::ModeAppWatch,
            TextKey::ManualRefreshHint,
            TextKey::DebugPanelTitle,
            TextKey::ReportLabelSummary,
            TextKey::ReportLabelCause,
            TextKey::ReportLabelRemediation,
            TextKey::ReportLabelDebug,
            TextKey::CliScaffoldReady,
            TextKey::GuiScaffoldReady,
            TextKey::GuiFeatureDisabled,
            TextKey::UsageHint,
        ];
        for key in keys {
            assert!(!t(Language::En, key).is_empty(), "empty EN for {key:?}");
            assert!(!t(Language::Ru, key).is_empty(), "empty RU for {key:?}");
        }
    }
}
