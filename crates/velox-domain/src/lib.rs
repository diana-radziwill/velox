//! Платформонезависимые модели Velox.

/// Идентификатор виртуальной машины.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VmId(pub String);

/// Тип гостевой операционной системы.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestOs {
    Windows,
    Linux,
    Other,
}

/// Базовая конфигурация виртуальной машины.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmConfig {
    pub id: VmId,
    pub name: String,
    pub guest: GuestOs,
    pub vcpus: u16,
    pub memory_mib: u64,
}

/// Логическое состояние исполнения виртуальной машины.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmState {
    Stopped,
    Starting,
    Running,
    Paused,
    Stopping,
    Failed,
}
