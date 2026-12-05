//! Wayland clipboard bridge: один явно выбранный guest, фоновые ограниченные I/O.
use std::{
    io::{Read, Write},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

const LIMIT: usize = 8192;
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub struct Bridge {
    pub vm_id: String,
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<String>>,
}

impl Bridge {
    /// Разрешение только на время жизни этого объекта, не сохраняется.
    pub fn start(vm_id: String) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new("starting".into()));
        let worker_stop = Arc::clone(&stop);
        let worker_status = Arc::clone(&status);
        let id = vm_id.clone();
        let owner = format!(
            "{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        );
        thread::spawn(move || {
            run(&id, &owner, &worker_stop, &worker_status);
            let _ = crate::ipc::clipboard(&id, &owner, false, None);
        });
        Self {
            vm_id,
            stop,
            status,
        }
    }

    pub fn status(&self) -> String {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

fn valid(text: &str) -> bool {
    !text.is_empty() && text.len() <= LIMIT && !text.contains('\0')
}

/// Считывает только допустимый текст, без добавленного wl-paste перевода строки.
fn read() -> Result<Option<String>, String> {
    let mut child = Command::new("timeout")
        .args(["2s", "wl-paste", "--no-newline", "--type", "text"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| "wl-paste/timeout unavailable")?;
    let mut bytes = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        let result = stdout.take((LIMIT + 1) as u64).read_to_end(&mut bytes);
        if result.is_err() || bytes.len() > LIMIT {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
    }
    let status = child.wait().map_err(|_| "wl-paste wait failed")?;
    if status.code() == Some(124) || status.code() == Some(127) {
        return Err("wl-paste unavailable / timeout".into());
    }
    if !status.success() {
        return Ok(None);
    }
    Ok(String::from_utf8(bytes).ok().filter(|text| valid(text)))
}

/// wl-copy владеет Wayland selection после завершения запуска.
fn write(text: &str) -> Result<(), String> {
    if !valid(text) {
        return Err("clipboard limit".into());
    }
    let mut child = Command::new("timeout")
        .args(["2s", "wl-copy", "--type", "text/plain;charset=utf-8"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "wl-copy/timeout unavailable")?;
    let result = child
        .stdin
        .take()
        .ok_or("wl-copy stdin")
        .and_then(|mut input| {
            input
                .write_all(text.as_bytes())
                .map_err(|_| "wl-copy write failed")
        });
    let status = child.wait().map_err(|_| "wl-copy wait failed")?;
    result?;
    if status.success() {
        Ok(())
    } else {
        Err("wl-copy failed".into())
    }
}

fn run(id: &str, owner: &str, stop: &AtomicBool, status: &Mutex<String>) {
    let mut baseline: Option<Option<String>> = None;
    while !stop.load(Ordering::Acquire) {
        let result = (|| {
            let current = read()?;
            if stop.load(Ordering::Acquire) {
                return Ok(());
            }
            let changed = baseline.as_ref().is_some_and(|old| old != &current);
            let outgoing = if changed { current.clone() } else { None };
            let remote = crate::ipc::clipboard(id, owner, true, outgoing.clone())?;
            baseline = Some(current);
            if stop.load(Ordering::Acquire) {
                return Ok(());
            }
            if outgoing.is_none()
                && let Some(text) = remote
            {
                // Не затираем локальное копирование, произошедшее во время IPC.
                if read()? == baseline.clone().flatten() {
                    write(&text)?;
                    baseline = Some(Some(text));
                }
            }
            Ok::<(), String>(())
        })();
        let message = match result {
            Ok(()) => "enabled · text only".into(),
            Err(error) => {
                baseline = None;
                let _ = crate::ipc::clipboard(id, owner, false, None);
                error
            }
        };
        *status.lock().unwrap_or_else(|e| e.into_inner()) = message;
        for _ in 0..5 {
            if stop.load(Ordering::Acquire) {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}
