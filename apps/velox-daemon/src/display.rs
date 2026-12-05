//! Последний запрос дисплея одной ВМ, без очереди и блокировок VGP.
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use velox_protocol::display::{DisplayRequest, DisplayResult};

const DEADLINE: Duration = Duration::from_secs(8);

#[derive(Default)]
pub struct Display {
    serial: u32,
    job: Option<Job>,
}

struct Job {
    request: DisplayRequest,
    session: u32,
    created: Instant,
    sent: bool,
    result: Option<DisplayResult>,
}

impl Display {
    /// Заменяет старое задание, привязывая новое к подтверждённой сессии.
    pub fn queue(
        &mut self,
        width: u16,
        height: u16,
        nearest: bool,
        session: u32,
    ) -> Result<u32, String> {
        let serial = self.serial.checked_add(1).unwrap_or(1);
        let request = DisplayRequest {
            serial,
            width,
            height,
            nearest,
        };
        if !request.valid() {
            return Err("invalid display dimensions".into());
        }
        self.serial = serial;
        self.job = Some(Job {
            request,
            session,
            created: Instant::now(),
            sent: false,
            result: None,
        });
        Ok(serial)
    }

    /// Отменяет ещё не завершённое задание при разрыве соединения.
    pub fn cancel(&mut self) {
        if let Some(job) = &mut self.job
            && job.result.is_none()
        {
            job.result = Some(DisplayResult::failure(job.request.serial, 4));
        }
    }

    fn expire(&mut self) {
        if self
            .job
            .as_ref()
            .is_some_and(|job| job.created.elapsed() >= DEADLINE)
        {
            self.cancel();
        }
    }

    /// Выдаёт задание один раз только для исходной пользовательской сессии.
    pub fn next(&mut self, session: Option<u32>) -> Option<DisplayRequest> {
        self.expire();
        if self
            .job
            .as_ref()
            .is_some_and(|job| Some(job.session) != session)
        {
            self.cancel();
        }
        let job = self.job.as_mut()?;
        if job.sent || job.result.is_some() {
            return None;
        }
        job.sent = true;
        Some(job.request)
    }

    /// Старые или неподтверждённые ответы не меняют новое задание.
    pub fn accept(&mut self, value: DisplayResult) {
        self.expire();
        if let Some(job) = &mut self.job
            && job.sent
            && job.result.is_none()
            && value.serial == job.request.serial
            && value.valid()
            && (job.request.nearest
                || value.code != 1
                || (job.request.width, job.request.height) == (value.width, value.height))
        {
            job.result = Some(value);
        }
    }

    /// Возвращает состояние по serial; Windows ACK отличается от кадра RFB.
    pub fn snapshot(&mut self, serial: u32) -> Value {
        self.expire();
        let Some(job) = self.job.as_ref().filter(|job| job.request.serial == serial) else {
            return json!({"status": "superseded"});
        };
        match job.result {
            Some(result) => json!({
                "status": match result.code {
                    1 => "applied", 2 => "unsupported", 3 => "failed", _ => "cancelled",
                },
                "width": result.width, "height": result.height,
            }),
            None => json!({"status": if job.sent { "sent" } else { "queued" }}),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_latest_request_and_matching_session() {
        let mut display = Display::default();
        let first = display.queue(800, 600, true, 1).unwrap();
        let second = display.queue(1280, 800, false, 1).unwrap();
        assert_ne!(first, second);
        assert_eq!(display.next(Some(1)).unwrap().serial, second);
        assert!(display.next(Some(1)).is_none());
        display.accept(DisplayResult {
            serial: first,
            width: 800,
            height: 600,
            code: 1,
        });
        assert_eq!(display.snapshot(second)["status"], "sent");
        display.accept(DisplayResult {
            serial: second,
            width: 800,
            height: 600,
            code: 1,
        });
        assert_eq!(display.snapshot(second)["status"], "sent");
        assert!(display.next(Some(2)).is_none());
        assert_eq!(display.snapshot(second)["status"], "cancelled");
    }
}
