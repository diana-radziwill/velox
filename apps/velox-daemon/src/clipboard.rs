//! Краткосрочное разрешение на обмен только с выбранной ВМ.
use std::time::{Duration, Instant};
use velox_protocol::{Message, clipboard::valid};

const LEASE: Duration = Duration::from_secs(8);

#[derive(Default)]
pub struct Clipboard {
    owner: Option<String>,
    renewed: Option<Instant>,
    pending: Option<String>,
    received: Option<String>,
    reset: bool,
}

impl Clipboard {
    /// Продлевает разрешение от Desktop, хранит только последнее изменение.
    pub fn renew(&mut self, owner: &str, text: Option<String>) -> Option<String> {
        if self.owner.as_deref() != Some(owner) || !self.active() {
            self.clear();
            self.owner = Some(owner.into());
        }
        self.renewed = Some(Instant::now());
        if let Some(text) = text.filter(|text| valid(text)) {
            self.pending = Some(text);
            self.received = None;
        }
        self.received.take()
    }

    /// Отзывает разрешение и удаляет содержимое из памяти.
    pub fn revoke(&mut self, owner: Option<&str>) {
        if owner.is_none() || self.owner.as_deref() == owner {
            self.clear();
        }
    }

    fn clear(&mut self) {
        self.owner = None;
        self.renewed = None;
        self.pending = None;
        self.received = None;
        self.reset = true;
    }

    fn active(&self) -> bool {
        self.renewed.is_some_and(|at| at.elapsed() < LEASE)
    }

    /// Выбирает команду для VGP, не удерживая lock при обмене.
    pub fn next(&mut self, session_connected: bool) -> (Message, Option<String>) {
        if !self.active() || !session_connected {
            self.clear();
            return (Message::ClipboardOff, None);
        }
        if self.reset {
            self.reset = false;
            return (Message::ClipboardOff, None);
        }
        (
            Message::ClipboardSync(self.pending.take()),
            self.owner.clone(),
        )
    }

    /// Игнорирует ответы от отменённого или заменённого сеанса обмена.
    pub fn accept(&mut self, owner: Option<&str>, text: Option<String>) {
        if self.active()
            && owner.is_some()
            && self.owner.as_deref() == owner
            && let Some(text) = text.filter(|text| valid(text))
            && self.pending.is_none()
        {
            self.received = Some(text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disabled_and_revoked_do_not_transfer() {
        let mut clip = Clipboard::default();
        assert_eq!(clip.next(true).0, Message::ClipboardOff);
        clip.renew("a", Some("new".into()));
        assert_eq!(clip.next(true).0, Message::ClipboardOff);
        assert_eq!(
            clip.next(true).0,
            Message::ClipboardSync(Some("new".into()))
        );
        clip.revoke(Some("a"));
        clip.accept(Some("a"), Some("late".into()));
        assert_eq!(clip.renew("b", None), None);
        assert_eq!(clip.next(false).0, Message::ClipboardOff);
    }
}
