//! Реестр конфигураций виртуальных машин в памяти.

use std::collections::HashMap;
use velox_config::{ValidationError, validate};
use velox_domain::{VmConfig, VmId};

/// Причина отказа в регистрации виртуальной машины.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegisterError {
    /// Конфигурация нарушает инварианты.
    Invalid(Vec<ValidationError>),
    /// Идентификатор уже существует.
    DuplicateId,
}

/// Реестр виртуальных машин без привязки к файловой системе.
#[derive(Debug, Default)]
pub struct VmRegistry {
    machines: HashMap<VmId, VmConfig>,
}

impl VmRegistry {
    /// Создаёт пустой реестр.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Регистрирует конфигурацию после проверки.
    ///
    /// # Ошибки
    /// Возвращает ошибку при недопустимой конфигурации или повторном ID.
    pub fn register(&mut self, config: VmConfig) -> Result<(), RegisterError> {
        validate(&config).map_err(RegisterError::Invalid)?;
        if self.machines.contains_key(&config.id) {
            return Err(RegisterError::DuplicateId);
        }
        self.machines.insert(config.id.clone(), config);
        Ok(())
    }

    /// Находит конфигурацию по идентификатору.
    #[must_use]
    pub fn get(&self, id: &VmId) -> Option<&VmConfig> {
        self.machines.get(id)
    }

    /// Возвращает число зарегистрированных машин.
    #[must_use]
    pub fn len(&self) -> usize {
        self.machines.len()
    }

    /// Показывает, пуст ли реестр.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.machines.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use velox_domain::GuestOs;

    fn machine(id: &str) -> VmConfig {
        VmConfig {
            id: VmId(id.into()),
            name: "Windows".into(),
            guest: GuestOs::Windows,
            vcpus: 4,
            memory_mib: 8192,
        }
    }

    #[test]
    fn registration_and_lookup() {
        let mut registry = VmRegistry::new();
        assert!(registry.is_empty());
        assert_eq!(registry.register(machine("vm1")), Ok(()));
        assert_eq!(registry.len(), 1);
        assert!(registry.get(&VmId("vm1".into())).is_some());
    }

    #[test]
    fn duplicate_id_is_rejected() {
        let mut registry = VmRegistry::new();
        assert_eq!(registry.register(machine("vm1")), Ok(()));
        assert_eq!(
            registry.register(machine("vm1")),
            Err(RegisterError::DuplicateId)
        );
        assert_eq!(registry.len(), 1);
    }

    #[test]
    fn invalid_machine_is_not_registered() {
        let mut registry = VmRegistry::new();
        assert!(matches!(
            registry.register(machine("bad id")),
            Err(RegisterError::Invalid(_))
        ));
        assert!(registry.is_empty());
    }
}
