//! Запускает и контролирует swtpm 2.0 для конкретной Windows ВМ.
//!
//! Состояние TPM остаётся на диске после выключения; процесс и сокет живут
//! только вместе с QEMU-сессией. Не удалять постоянное TPM-состояние:
//! BitLocker и другие функции Windows могут от него зависеть.

use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Владелец одного процесса swtpm 2.0.
pub struct SwtpmProcess {
    child: Child,
    socket: PathBuf,
}

impl SwtpmProcess {
    /// Запускает swtpm с постоянным состоянием конкретной ВМ.
    ///
    /// Созданные ключи TPM сохраняются между запусками; Unix socket временный.
    /// # Ошибки
    /// Возвращает сбой запуска, прав доступа или ожидания сокета.
    pub fn start(vm_id: &str, state_dir: &Path) -> Result<Self, String> {
        if vm_id.is_empty()
            || vm_id.len() > 64
            || !vm_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err("недопустимый ID для состояния TPM".into());
        }
        let root = state_dir.join("vms");
        ensure_private_directory(&root).map_err(|error| error.to_string())?;
        let vm = root.join(vm_id);
        ensure_private_directory(&vm).map_err(|error| error.to_string())?;
        let tpm_state = vm.join("tpm2");
        ensure_private_directory(&tpm_state).map_err(|error| error.to_string())?;

        // Для каждой попытки — уникальный сокет. Это не затрагивает прежнее
        // состояние даже при неожиданном завершении старого демона.
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .ok_or("XDG_RUNTIME_DIR не задан")?
            .join("velox");
        ensure_private_directory(&runtime).map_err(|error| error.to_string())?;
        static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let serial = SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let socket = runtime.join(format!("tpm-{}-{serial}.sock", std::process::id()));
        if socket.as_os_str().len() >= 100 {
            return Err("слишком длинный путь к TPM socket".into());
        }

        let mut child = Command::new("swtpm")
            .arg("socket")
            .arg("--tpm2")
            .arg("--tpmstate")
            .arg(format!("dir={}", tpm_state.display()))
            .arg("--ctrl")
            .arg(format!("type=unixio,path={}", socket.display()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|error| format!("не удалось запустить swtpm: {error}"))?;

        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            if fs::symlink_metadata(&socket).is_ok_and(|metadata| metadata.file_type().is_socket())
            {
                return Ok(Self { child, socket });
            }
            if child
                .try_wait()
                .map_err(|error| error.to_string())?
                .is_some()
            {
                return Err("swtpm завершился до создания сокета".into());
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err("swtpm не создал сокет за 8 секунд".into());
            }
            thread::sleep(Duration::from_millis(40));
        }
    }

    /// Путь сокета для аргументов QEMU -chardev.
    pub fn socket(&self) -> &Path {
        &self.socket
    }
}

impl Drop for SwtpmProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.socket);
    }
}

/// Проверяет, что каталог приватный и не является символьной ссылкой.
fn ensure_private_directory(path: &Path) -> io::Result<()> {
    if !path.exists() {
        let mut builder = DirBuilder::new();
        builder.mode(0o700).recursive(true);
        builder.create(path)?;
    }
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || metadata.permissions().mode() & 0o077 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "TPM требует приватный каталог 0700",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_path_traversal_without_launching_swtpm() {
        assert!(SwtpmProcess::start("../unsafe", Path::new("/none")).is_err());
    }
}
