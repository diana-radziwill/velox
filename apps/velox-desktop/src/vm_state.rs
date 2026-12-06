//! Строгие правила доступности команд для состояния QMP.
//!
//! UI не должен отправлять опасные команды по устаревшему/неизвестному
//! состоянию. Это UX-защита, не авторизация на стороне демона.

/// Возвращает понятное пользователю описание статуса QMP.
pub fn label(state: &str) -> &'static str {
    match state {
        "running" => "Работает",
        "paused" => "На паузе",
        "suspended" => "Спит",
        "prelaunch" => "Готова к запуску",
        "stopped" => "Выключена",
        "shutdown" => "Выключается",
        "unavailable" => "Связь недоступна",
        _ => "Неизвестное состояние",
    }
}

/// Цвет статуса (RGB), используемый в списке ВМ.
pub fn color(state: &str) -> u32 {
    match state {
        "running" => 0x67d9a1,
        "paused" | "prelaunch" | "suspended" => 0xe9b86d,
        "stopped" => 0x9aa9bd,
        "shutdown" => 0xe9b86d,
        _ => 0xe28b93,
    }
}

/// Проверяет, допустимо ли действие при текущем состоянии.
///
/// Неизвестные/недоступные статусы закрыты для изменения жизненного цикла.
/// Состояние принудительной остановки проверяется заново и в UI, и демоном.
pub fn allows(command: &str, state: &str) -> bool {
    match command {
        "vm-start" => state == "stopped",
        "vm-pause" => state == "running",
        "vm-resume" => matches!(state, "paused" | "prelaunch" | "suspended"),
        "vm-shutdown" => state == "running",
        "vm-force-stop" => matches!(state, "running" | "paused" | "prelaunch" | "suspended"),
        // Viewer только читает экран и передаёт ввод, не изменяя состояние
        // жизненного цикла. При временной потере QMP разрешаем попробовать
        // подключиться напрямую к RFB/SPICE; демон проверит живость QEMU.
        "vm-viewer" => matches!(
            state,
            "running" | "paused" | "prelaunch" | "suspended" | "unavailable"
        ),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopped_only_starts() {
        assert!(allows("vm-start", "stopped"));
        for command in [
            "vm-pause",
            "vm-resume",
            "vm-shutdown",
            "vm-force-stop",
            "vm-viewer",
        ] {
            assert!(!allows(command, "stopped"), "{command}");
        }
    }

    #[test]
    fn running_can_pause_shutdown_or_view() {
        for command in ["vm-pause", "vm-shutdown", "vm-force-stop", "vm-viewer"] {
            assert!(allows(command, "running"), "{command}");
        }
        assert!(!allows("vm-start", "running"));
        assert!(!allows("vm-resume", "running"));
    }

    #[test]
    fn paused_and_prelaunch_only_resume_view_or_force_stop() {
        for state in ["paused", "prelaunch"] {
            for command in ["vm-resume", "vm-force-stop", "vm-viewer"] {
                assert!(allows(command, state), "{command} / {state}");
            }
            for command in ["vm-start", "vm-pause", "vm-shutdown"] {
                assert!(!allows(command, state), "{command} / {state}");
            }
        }
    }

    #[test]
    fn suspended_can_wake_view_or_explicitly_force_stop() {
        assert_eq!(label("suspended"), "Спит");
        for command in ["vm-resume", "vm-viewer", "vm-force-stop"] {
            assert!(allows(command, "suspended"));
        }
        for command in ["vm-start", "vm-pause", "vm-shutdown"] {
            assert!(!allows(command, "suspended"));
        }
    }

    #[test]
    fn qmp_timeout_allows_viewer_but_not_lifecycle_commands() {
        assert!(allows("vm-viewer", "unavailable"));
        for command in [
            "vm-start",
            "vm-pause",
            "vm-resume",
            "vm-shutdown",
            "vm-force-stop",
        ] {
            assert!(!allows(command, "unavailable"));
        }
    }

    #[test]
    fn unknown_states_fail_closed() {
        for state in ["unavailable", "unknown", "shutdown", "", "io-error"] {
            for command in [
                "vm-start",
                "vm-pause",
                "vm-resume",
                "vm-shutdown",
                "vm-force-stop",
            ] {
                assert!(!allows(command, state), "{command} / {state}");
            }
        }
        // Только "unavailable" допускает безопасную попытку Viewer.
        for state in ["unknown", "shutdown", "", "io-error"] {
            assert!(!allows("vm-viewer", state), "{state}");
        }
    }
}
