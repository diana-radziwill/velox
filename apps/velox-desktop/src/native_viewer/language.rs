//! Автоматическая синхронизация только при подтверждённом захвате.
//! После освобождения допускается одна короткая передача последнего HKL.
mod hyprland;

use crate::ipc;
use serde_json::Value;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_millis(150);
const HANDOFF: Duration = Duration::from_millis(2200);
static CAPTURE_EPOCH: AtomicU64 = AtomicU64::new(0);
const DEADLINE: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    Us,
    Ru,
}

impl Layout {
    /// Сопоставляет полные проверенные HKL, а не только LANGID.
    fn from_hkl(value: &str) -> Option<Self> {
        match u64::from_str_radix(value, 16).ok()? {
            0x0409_0409 => Some(Self::Us),
            0x0419_0419 => Some(Self::Ru),
            _ => None,
        }
    }

    /// Отдельный вариант XKB не подменяется стандартной раскладкой.
    fn from_xkb(layout: &str, variant: &str) -> Option<Self> {
        match (layout, variant) {
            ("us", "") => Some(Self::Us),
            ("ru", "") => Some(Self::Ru),
            _ => None,
        }
    }

    fn hkl(self) -> &'static str {
        match self {
            Self::Us => "0000000004090409",
            Self::Ru => "0000000004190419",
        }
    }
}

struct Guest {
    session: u64,
    active: Layout,
    loaded: Vec<Layout>,
}

impl Guest {
    /// При неизвестной раскладке или отсутствии сессии не угадывает язык.
    fn parse(value: &Value) -> Result<Self, String> {
        if value["status"] != "connected"
            || value["session_agent"] != "connected"
            || !value["agent_version"]
                .as_str()
                .is_some_and(|version| version.contains("+layout2"))
        {
            return Err("Guest Tools / session unavailable".into());
        }
        let session = value["session_id"].as_u64().ok_or("missing session id")?;
        let layout = &value["layout"];
        let active = layout["active_hkl"]
            .as_str()
            .and_then(Layout::from_hkl)
            .ok_or("unknown active HKL")?;
        let loaded: Vec<_> = layout["loaded_hkl"]
            .as_array()
            .ok_or("missing HKL list")?
            .iter()
            .filter_map(|value| value.as_str().and_then(Layout::from_hkl))
            .collect();
        if !loaded.contains(&active) {
            return Err("active HKL not loaded".into());
        }
        Ok(Self {
            session,
            active,
            loaded,
        })
    }
}

/// Поколение захвата: нечётное — активен, чётное — отпущен.
/// Проверяется заново непосредственно перед каждым изменением раскладки.
struct Shared {
    generation: AtomicU64,
    epoch: AtomicU64,
    origin: Instant,
    released_ms: AtomicU64,
    stopped: AtomicBool,
    status: Mutex<String>,
}

impl Shared {
    fn active(&self, generation: u64) -> bool {
        generation % 2 == 1
            && !self.stopped.load(Ordering::Acquire)
            && self.generation.load(Ordering::Acquire) == generation
            && self.owns_capture()
    }

    /// Другой Viewer или новый захват отменяет старую передачу.
    fn owns_capture(&self) -> bool {
        self.epoch.load(Ordering::Acquire) == CAPTURE_EPOCH.load(Ordering::Acquire)
    }

    /// Только короткое окно после реального освобождения захвата.
    fn handing_off(&self, generation: u64) -> bool {
        generation != 0
            && generation % 2 == 0
            && !self.stopped.load(Ordering::Acquire)
            && self.generation.load(Ordering::Acquire) == generation
            && self.owns_capture()
            && self.origin.elapsed().saturating_sub(Duration::from_millis(
                self.released_ms.load(Ordering::Acquire),
            )) < HANDOFF
    }

    fn report(&self, value: &str) {
        if let Ok(mut status) = self.status.lock() {
            if status.as_str() != value {
                *status = value.to_owned();
            }
        }
    }
}

/// UI передаёт только состояние захвата. Процессы и IPC выполняются отдельно.
pub(super) struct Handle {
    shared: Arc<Shared>,
}

impl Handle {
    /// Явный выбор устройства нужен, когда main — виртуальная клавиатура Fcitx5.
    pub(super) fn start(id: String) -> Self {
        let keyboard = std::env::var("VELOX_LAYOUT_KEYBOARD")
            .ok()
            .filter(|name| hyprland::valid_name(name));
        let shared = Arc::new(Shared {
            generation: AtomicU64::new(0),
            epoch: AtomicU64::new(0),
            origin: Instant::now(),
            released_ms: AtomicU64::new(0),
            stopped: AtomicBool::new(false),
            status: Mutex::new(if keyboard.is_some() {
                "lang: idle".into()
            } else {
                "lang: off".into()
            }),
        });
        if let Some(keyboard) = keyboard {
            let worker = Arc::clone(&shared);
            thread::spawn(move || run(&id, &keyboard, &worker));
        }
        Self { shared }
    }

    /// Не ждёт фонового worker и не выполняет IPC в UI-потоке.
    pub(super) fn set_captured(&self, captured: bool) {
        let current = self.shared.generation.load(Ordering::Relaxed);
        if (current % 2 == 1) != captured {
            if captured {
                let epoch = CAPTURE_EPOCH.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
                self.shared.epoch.store(epoch, Ordering::Release);
            } else {
                self.shared.released_ms.store(
                    self.shared.origin.elapsed().as_millis() as u64,
                    Ordering::Release,
                );
            }
            self.shared.generation.fetch_add(1, Ordering::Release);
        }
    }

    /// Диагностика не должна задерживать рендер при занятом worker.
    pub(super) fn status(&self) -> String {
        self.shared
            .status
            .try_lock()
            .map(|status| status.clone())
            .unwrap_or_else(|_| "lang: busy".into())
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.set_captured(false);
        self.shared.stopped.store(true, Ordering::Release);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Entry,
    Waiting { session: u64, target: Layout },
    Tracking { session: u64, last: Layout },
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    None,
    Guest(Layout),
    Host(Layout),
}

impl Phase {
    /// При входе Linux — источник; после подтверждения только Windows.
    /// Старый HKL в Waiting никогда не отправляется обратно на хост.
    fn observe(self, session: u64, guest: Layout, host: Option<Layout>) -> (Self, Action) {
        match self {
            Self::Entry => match host {
                Some(target) if target == guest => (
                    Self::Tracking {
                        session,
                        last: guest,
                    },
                    Action::None,
                ),
                Some(target) => (Self::Waiting { session, target }, Action::Guest(target)),
                None => (Self::Entry, Action::None),
            },
            Self::Waiting {
                session: expected,
                target,
            } if expected == session => {
                if guest == target {
                    (
                        Self::Tracking {
                            session,
                            last: guest,
                        },
                        Action::None,
                    )
                } else {
                    (self, Action::None)
                }
            }
            Self::Tracking {
                session: expected,
                last,
            } if expected == session => {
                if last == guest {
                    (self, Action::None)
                } else {
                    (
                        Self::Tracking {
                            session,
                            last: guest,
                        },
                        Action::Host(guest),
                    )
                }
            }
            _ => (Self::Failed, Action::None),
        }
    }
}

/// Разрешаем финальную передачу только из подтверждённого Tracking.
fn release_tracking(phase: Phase, old: u64, new: u64) -> Option<(u64, Layout)> {
    if old % 2 == 1
        && new == old.wrapping_add(1)
        && let Phase::Tracking { session, last } = phase
    {
        return Some((session, last));
    }
    None
}

/// Один последовательный worker на Viewer; нет очереди запросов или эха.
/// Быстрые переходы захвата сбрасывают фазу, а не повторяют старый запрос.
fn run(id: &str, keyboard: &str, shared: &Shared) {
    let mut generation = 0;
    let mut phase = Phase::Entry;
    let mut entered = Instant::now();
    let mut handoff = None;
    while !shared.stopped.load(Ordering::Acquire) {
        let current = shared.generation.load(Ordering::Acquire);
        if current != generation {
            handoff = release_tracking(phase, generation, current);
            generation = current;
            phase = Phase::Entry;
            entered = Instant::now();
            shared.report(if current % 2 == 1 {
                "lang: entry"
            } else if handoff.is_some() {
                "lang: handoff"
            } else {
                "lang: idle"
            });
        }
        if let Some((session, last)) = handoff {
            if !shared.handing_off(generation) {
                handoff = None;
                shared.report("lang: idle");
            } else {
                match final_observation(id, keyboard, shared, generation, session, last) {
                    Ok(false) => {}
                    Ok(true) => {
                        handoff = None;
                        shared.report("lang: idle");
                    }
                    Err(error) => {
                        handoff = None;
                        shared.report(&format!("lang: {error}"));
                    }
                }
            }
        }
        if shared.active(generation) && phase != Phase::Failed {
            if matches!(phase, Phase::Entry | Phase::Waiting { .. }) && entered.elapsed() > DEADLINE
            {
                phase = Phase::Failed;
                shared.report("lang: timeout");
            } else {
                match step(id, keyboard, shared, generation, phase) {
                    Ok(next) if shared.active(generation) => {
                        phase = next;
                        let status = match phase {
                            Phase::Entry => "lang: entry",
                            Phase::Waiting { .. } => "lang: waiting",
                            Phase::Tracking {
                                last: Layout::Us, ..
                            } => "lang: US",
                            Phase::Tracking {
                                last: Layout::Ru, ..
                            } => "lang: RU",
                            Phase::Failed => "lang: stopped",
                        };
                        shared.report(status);
                    }
                    Ok(_) => {}
                    Err(error) => {
                        if shared.active(generation) {
                            shared.report(&format!("lang: {error}"));
                        }
                    }
                }
            }
        }
        thread::sleep(POLL);
    }
}

/// Ищет последнее изменение Windows после выхода, не меняет Windows и
/// не перезаписывает новое состояние хоста. true означает завершение передачи.
fn final_observation(
    id: &str,
    keyboard: &str,
    shared: &Shared,
    generation: u64,
    session: u64,
    last: Layout,
) -> Result<bool, String> {
    let value = ipc::language_snapshot(id)?;
    if value["status"] != "connected" || value["session_id"].as_u64() != Some(session) {
        return Ok(true);
    }
    let Ok(guest) = Guest::parse(&value) else {
        return Ok(false);
    };
    if guest.active == last {
        return Ok(false);
    }
    hyprland::apply_if_unchanged(keyboard, last, guest.active, || {
        shared.handing_off(generation)
    })?;
    Ok(true)
}

/// Читает наблюдение, вычисляет одно действие и проверяет поколение перед IPC.
/// При ошибке изменения не повторяются автоматически в том же захвате.
fn step(
    id: &str,
    keyboard: &str,
    shared: &Shared,
    generation: u64,
    phase: Phase,
) -> Result<Phase, String> {
    let guest = Guest::parse(&ipc::language_snapshot(id)?)?;
    let host = if phase == Phase::Entry {
        Some(hyprland::read(keyboard)?.active()?)
    } else {
        None
    };
    let (next, action) = phase.observe(guest.session, guest.active, host);
    if !shared.active(generation) {
        return Ok(phase);
    }
    match action {
        Action::Guest(target) => {
            if !guest.loaded.contains(&target) {
                shared.report("lang: HKL not loaded");
                return Ok(Phase::Failed);
            }
            if let Err(error) = ipc::language_set(id, target.hkl()) {
                eprintln!("Velox Language: {error}");
                return Ok(Phase::Failed);
            }
        }
        Action::Host(target) => {
            if let Err(error) = hyprland::apply(keyboard, target, || shared.active(generation)) {
                eprintln!("Velox Language: {error}");
                return Ok(Phase::Failed);
            }
        }
        Action::None => {}
    }
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_is_authoritative_only_until_guest_confirmation() {
        let (waiting, action) = Phase::Entry.observe(1, Layout::Us, Some(Layout::Ru));
        assert_eq!(action, Action::Guest(Layout::Ru));
        assert_eq!(
            waiting.observe(1, Layout::Us, None),
            (waiting, Action::None)
        );
        let (tracking, action) = waiting.observe(1, Layout::Ru, None);
        assert_eq!(action, Action::None);
        let (next, action) = tracking.observe(1, Layout::Us, None);
        assert_eq!(action, Action::Host(Layout::Us));
        assert_eq!(next.observe(1, Layout::Us, None), (next, Action::None));
        assert_eq!(
            next.observe(2, Layout::Ru, None),
            (Phase::Failed, Action::None)
        );
    }

    #[test]
    fn stale_capture_generation_is_rejected() {
        let shared = Shared {
            generation: AtomicU64::new(1),
            epoch: AtomicU64::new(CAPTURE_EPOCH.load(Ordering::Acquire)),
            origin: Instant::now(),
            released_ms: AtomicU64::new(0),
            stopped: AtomicBool::new(false),
            status: Mutex::new(String::new()),
        };
        assert!(shared.active(1));
        shared.generation.store(2, Ordering::Release);
        assert!(!shared.active(1));
        shared.generation.store(3, Ordering::Release);
        assert!(!shared.active(1));
        assert!(shared.active(3));
    }

    #[test]
    fn release_only_hands_off_confirmed_tracking() {
        let tracking = Phase::Tracking {
            session: 7,
            last: Layout::Ru,
        };
        assert_eq!(release_tracking(tracking, 1, 2), Some((7, Layout::Ru)));
        assert_eq!(release_tracking(tracking, 1, 4), None);
        assert_eq!(
            release_tracking(
                Phase::Waiting {
                    session: 7,
                    target: Layout::Ru
                },
                1,
                2
            ),
            None
        );
        assert_eq!(release_tracking(Phase::Entry, 1, 2), None);
        assert_eq!(release_tracking(tracking, 2, 3), None);
    }

    #[test]
    fn unknown_variants_are_not_guessed() {
        assert_eq!(Layout::from_hkl("00000000F0020409"), None);
        assert_eq!(Layout::from_xkb("us", "dvorak"), None);
        assert_eq!(Layout::from_xkb("ru", ""), Some(Layout::Ru));
    }
}
