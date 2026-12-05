//! Боковые кнопки мыши через типизированный IPC демона, без блокировки UI.

use std::sync::mpsc::{self, SyncSender};
use std::thread;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SideButton {
    Back,
    Forward,
}

impl SideButton {
    /// Linux BTN_SIDE/BTN_BACK и BTN_EXTRA/BTN_FORWARD.
    pub(super) fn from_evdev(code: u32) -> Option<Self> {
        match code {
            0x113 | 0x116 => Some(Self::Back),
            0x114 | 0x115 => Some(Self::Forward),
            _ => None,
        }
    }

    /// Индекс состояния для каждой отдельной кнопки.
    pub(super) fn index(self) -> usize {
        match self {
            Self::Back => 0,
            Self::Forward => 1,
        }
    }

    /// Ограниченный словарь IPC: никакого произвольного QMP.
    fn name(self) -> &'static str {
        match self {
            Self::Back => "back",
            Self::Forward => "forward",
        }
    }
}

pub(super) const SIDE_BUTTONS: [SideButton; 2] = [SideButton::Back, SideButton::Forward];

/// Фоновая FIFO: при переполнении закрываем канал и освобождаем кнопки.
pub(super) struct SideMouse {
    sender: Option<SyncSender<(SideButton, bool)>>,
}

impl SideMouse {
    /// Создаёт отдельный поток для медленных IPC-запросов.
    pub(super) fn new(id: String) -> Self {
        let (sender, receiver) = mpsc::sync_channel::<(SideButton, bool)>(32);
        thread::spawn(move || {
            let mut held = [false; 2];
            while let Ok((button, down)) = receiver.recv() {
                let index = button.index();
                if held[index] == down {
                    continue;
                }
                // Даже при тайм-ауте down мог дойти до QEMU.
                if down {
                    held[index] = true;
                }
                match crate::ipc::side_mouse_button(&id, button.name(), down) {
                    Ok(()) => held[index] = down,
                    Err(error) => {
                        eprintln!("Velox Viewer: боковая кнопка: {error}");
                        break;
                    }
                }
            }
            for button in SIDE_BUTTONS {
                if held[button.index()] {
                    let _ = crate::ipc::side_mouse_button(&id, button.name(), false);
                }
            }
        });
        Self {
            sender: Some(sender),
        }
    }

    /// Не блокирует рендер; при сбое прекращает передачу до открытия Viewer.
    pub(super) fn send(&mut self, button: SideButton, down: bool) {
        if let Some(sender) = &self.sender
            && sender.try_send((button, down)).is_err()
        {
            self.sender = None;
            eprintln!("Velox Viewer: канал боковых кнопок закрыт");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_side_and_navigation_buttons_only() {
        assert_eq!(SideButton::from_evdev(0x113), Some(SideButton::Back));
        assert_eq!(SideButton::from_evdev(0x116), Some(SideButton::Back));
        assert_eq!(SideButton::from_evdev(0x114), Some(SideButton::Forward));
        assert_eq!(SideButton::from_evdev(0x115), Some(SideButton::Forward));
        assert_eq!(SideButton::from_evdev(0x110), None);
        assert_eq!(SideButton::from_evdev(0x112), None);
    }
}
