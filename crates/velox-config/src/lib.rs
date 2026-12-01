//! Проверка конфигураций виртуальных машин без системных зависимостей.

use velox_domain::VmConfig;

/// Тип нарушения параметров виртуальной машины.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValidationError {
    /// Идентификатор отсутствует или содержит пробельные символы.
    InvalidId,
    /// Имя не содержит видимых символов.
    EmptyName,
    /// Число виртуальных процессоров равно нулю.
    ZeroVcpus,
    /// Запрошено менее 256 МиБ памяти.
    InsufficientMemory,
}

/// Проверяет минимальные инварианты конфигурации.
///
/// Проверка не сопоставляет ресурсы с возможностями конкретного хоста.
///
/// # Ошибки
/// Возвращает список всех найденных нарушений в порядке проверки.
pub fn validate(config: &VmConfig) -> Result<(), Vec<ValidationError>> {
    let mut errors = Vec::new();
    if config.id.0.is_empty() || config.id.0.chars().any(char::is_whitespace) {
        errors.push(ValidationError::InvalidId);
    }
    if config.name.trim().is_empty() {
        errors.push(ValidationError::EmptyName);
    }
    if config.vcpus == 0 {
        errors.push(ValidationError::ZeroVcpus);
    }
    if config.memory_mib < 256 {
        errors.push(ValidationError::InsufficientMemory);
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use velox_domain::{GuestOs, VmId};

    fn config() -> VmConfig {
        VmConfig {
            id: VmId("test-vm".into()),
            name: "Windows".into(),
            guest: GuestOs::Windows,
            vcpus: 4,
            memory_mib: 8192,
        }
    }

    #[test]
    fn accepts_valid_config() {
        assert_eq!(validate(&config()), Ok(()));
    }

    #[test]
    fn collects_all_errors() {
        let mut vm = config();
        vm.id = VmId("bad id".into());
        vm.name = "  ".into();
        vm.vcpus = 0;
        vm.memory_mib = 128;
        assert_eq!(
            validate(&vm),
            Err(vec![
                ValidationError::InvalidId,
                ValidationError::EmptyName,
                ValidationError::ZeroVcpus,
                ValidationError::InsufficientMemory,
            ])
        );
    }

    #[test]
    fn minimum_memory_is_allowed() {
        let mut vm = config();
        vm.memory_mib = 256;
        assert_eq!(validate(&vm), Ok(()));
    }
}
