//! Постоянные аппаратные идентификаторы для виртуальных машин Windows.
//!
//! Они назначаются при создании новой ВМ. Старые конфигурации без идентификаторов
//! продолжают работать с прежними стандартными значениями QEMU до согласованной миграции.

use crate::QemuCommand;
use std::ffi::OsString;

/// Идентификаторы SMBIOS и сетевого адаптера.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsIdentity {
    pub uuid: String,
    pub serial: String,
    pub mac: String,
}

impl WindowsIdentity {
    /// Валидирует форматы до передачи в QEMU без оболочки.
    #[must_use]
    pub fn valid(&self) -> bool {
        let u = self.uuid.as_bytes();
        let correct_uuid = u.len() == 36
            && u.iter().enumerate().all(|(i, b)| {
                if [8, 13, 18, 23].contains(&i) {
                    *b == b'-'
                } else {
                    b.is_ascii_hexdigit()
                }
            });
        let m = self.mac.as_bytes();
        let correct_mac = m.len() == 17
            && m.iter().enumerate().all(|(i, b)| {
                if [2, 5, 8, 11, 14].contains(&i) {
                    *b == b':'
                } else {
                    b.is_ascii_hexdigit()
                }
            });
        correct_uuid
            && correct_mac
            && self.serial.len() >= 4
            && self.serial.len() <= 40
            && self
                .serial
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    }
}

/// Добавляет QEMU UUID, SMBIOS и постоянный MAC без изменения иных устройств.
///
/// # Ошибки
/// Возвращает ошибку, если значения некорректны или отсутствует e1000.
pub fn apply_windows_identity(
    command: &mut QemuCommand,
    identity: &WindowsIdentity,
) -> Result<(), String> {
    if !identity.valid() {
        return Err("некорректные идентификаторы виртуального оборудования".into());
    }
    let adapter = command
        .args
        .iter_mut()
        .find(|arg| arg.to_str() == Some("e1000,netdev=net0"))
        .ok_or("не найден сетевой адаптер e1000 в профиле Windows")?;
    *adapter = format!("e1000,netdev=net0,mac={}", identity.mac).into();
    command.args.extend([
        OsString::from("-uuid"),
        OsString::from(&identity.uuid),
        OsString::from("-smbios"),
        OsString::from(format!(
            "type=1,manufacturer=Velox,product=Velox Virtual Machine,serial={}",
            identity.serial
        )),
    ]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable_identifiers_apply_without_replacing_other_args() {
        let identity = WindowsIdentity {
            uuid: "7a2c8594-1df4-4ca0-8197-1464df05ae61".into(),
            serial: "VELOX-1234AABB".into(),
            mac: "02:1a:2b:3c:4d:5e".into(),
        };
        let mut command = QemuCommand {
            executable: "qemu-system-x86_64".into(),
            args: vec!["-device".into(), "e1000,netdev=net0".into()],
        };
        apply_windows_identity(&mut command, &identity).unwrap();
        assert_eq!(command.args[1], "e1000,netdev=net0,mac=02:1a:2b:3c:4d:5e");
        assert_eq!(command.args[3], identity.uuid.as_str());
        assert_eq!(command.args.len(), 6);
    }

    #[test]
    fn invalid_identity_is_rejected() {
        let identity = WindowsIdentity {
            uuid: "../unsafe".into(),
            serial: "bad,serial".into(),
            mac: "bad".into(),
        };
        assert!(!identity.valid());
    }
}
