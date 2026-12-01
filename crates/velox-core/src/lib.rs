//! Платформонезависимые правила управления виртуальными машинами.

mod registry;

pub use registry::{RegisterError, VmRegistry};

use std::fmt;
use velox_domain::VmState;

/// Ошибка недопустимого изменения состояния.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransitionError {
    pub from: VmState,
    pub to: VmState,
}

impl fmt::Display for TransitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "недопустимый переход {:?} -> {:?}", self.from, self.to)
    }
}

impl std::error::Error for TransitionError {}

/// Контроллер логических переходов состояний ВМ.
#[derive(Debug, Clone)]
pub struct VmLifecycle {
    state: VmState,
}

impl VmLifecycle {
    /// Создаёт остановленную виртуальную машину.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: VmState::Stopped,
        }
    }

    /// Возвращает текущее состояние.
    #[must_use]
    pub fn state(&self) -> VmState {
        self.state
    }

    /// Проверяет и применяет переход.
    ///
    /// # Ошибки
    /// Возвращает ошибку при недопустимом переходе.
    pub fn transition(&mut self, next: VmState) -> Result<(), TransitionError> {
        let allowed = matches!(
            (self.state, next),
            (VmState::Stopped, VmState::Starting)
                | (
                    VmState::Starting,
                    VmState::Running | VmState::Failed | VmState::Stopping
                )
                | (
                    VmState::Running,
                    VmState::Paused | VmState::Stopping | VmState::Failed
                )
                | (
                    VmState::Paused,
                    VmState::Running | VmState::Stopping | VmState::Failed
                )
                | (VmState::Stopping, VmState::Stopped | VmState::Failed)
                | (VmState::Failed, VmState::Stopped | VmState::Starting)
        );
        if !allowed {
            return Err(TransitionError {
                from: self.state,
                to: next,
            });
        }
        self.state = next;
        Ok(())
    }
}

impl Default for VmLifecycle {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_lifecycle() {
        let mut vm = VmLifecycle::new();
        for state in [
            VmState::Starting,
            VmState::Running,
            VmState::Paused,
            VmState::Running,
            VmState::Stopping,
            VmState::Stopped,
        ] {
            assert_eq!(vm.transition(state), Ok(()));
        }
    }

    #[test]
    fn rejects_invalid_transition_without_changing_state() {
        let mut vm = VmLifecycle::new();
        assert!(vm.transition(VmState::Running).is_err());
        assert_eq!(vm.state(), VmState::Stopped);
    }
}
