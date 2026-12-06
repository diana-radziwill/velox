//! Однопозиционный канал событий между RFB-reader и async UI.

use std::future::poll_fn;
use std::sync::Mutex;
use std::task::{Poll, Waker};

struct State<T> {
    latest: Option<T>,
    waiter: Option<Waker>,
    closed: bool,
}

/// Канал с одним потребителем, без очереди и дополнительных зависимостей.
pub(crate) struct Mailbox<T> {
    state: Mutex<State<T>>,
}

impl<T> Default for Mailbox<T> {
    fn default() -> Self {
        Self {
            state: Mutex::new(State {
                latest: None,
                waiter: None,
                closed: false,
            }),
        }
    }
}

impl<T> Mailbox<T> {
    /// Заменяет непрочитанное событие; освобождение старого значения вне lock.
    pub(crate) fn publish(&self, value: T) -> Option<T> {
        let (previous, waiter) = {
            let mut state = self.state.lock().ok()?;
            if state.closed {
                return None;
            }
            (state.latest.replace(value), state.waiter.take())
        };
        if let Some(waiter) = waiter {
            waiter.wake();
        }
        previous
    }

    /// Получает событие без таймера. Регистрация waker и чтение атомарны
    /// относительно publish, поэтому уведомление не теряется.
    pub(crate) async fn next(&self) -> Option<T> {
        poll_fn(|cx| {
            let Ok(mut state) = self.state.lock() else {
                return Poll::Ready(None);
            };
            if let Some(value) = state.latest.take() {
                return Poll::Ready(Some(value));
            }
            if state.closed {
                return Poll::Ready(None);
            }
            if let Some(waiter) = &mut state.waiter {
                waiter.clone_from(cx.waker());
            } else {
                state.waiter = Some(cx.waker().clone());
            }
            Poll::Pending
        })
        .await
    }

    /// Завершает ожидание при уничтожении Viewer и запрещает новые события.
    pub(crate) fn close(&self) {
        let (pending, waiter) = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            state.closed = true;
            (state.latest.take(), state.waiter.take())
        };
        drop(pending);
        if let Some(waiter) = waiter {
            waiter.wake();
        }
    }

    #[cfg(test)]
    pub(crate) fn try_take(&self) -> Option<T> {
        self.state.lock().ok()?.latest.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;
    use std::pin::pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context, Wake};

    #[derive(Default)]
    struct Counter(AtomicUsize);

    impl Wake for Counter {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn publish_before_wait_keeps_only_latest() {
        let slot = Mailbox::default();
        assert_eq!(slot.publish(1), None);
        assert_eq!(slot.publish(2), Some(1));
        let mut next = pin!(slot.next());
        let mut cx = Context::from_waker(Waker::noop());
        assert_eq!(next.as_mut().poll(&mut cx), Poll::Ready(Some(2)));
    }

    #[test]
    fn publish_after_wait_wakes_and_coalesces() {
        let slot = Mailbox::default();
        let counter = Arc::new(Counter::default());
        let waker = Waker::from(counter.clone());
        let mut cx = Context::from_waker(&waker);
        let mut next = pin!(slot.next());
        assert_eq!(next.as_mut().poll(&mut cx), Poll::Pending);
        slot.publish(1);
        slot.publish(2);
        assert_eq!(counter.0.load(Ordering::Relaxed), 1);
        assert_eq!(next.as_mut().poll(&mut cx), Poll::Ready(Some(2)));
    }

    #[test]
    fn close_wakes_waiter_and_rejects_late_publication() {
        let slot = Mailbox::default();
        let counter = Arc::new(Counter::default());
        let waker = Waker::from(counter.clone());
        let mut cx = Context::from_waker(&waker);
        let mut next = pin!(slot.next());
        assert_eq!(next.as_mut().poll(&mut cx), Poll::Pending);
        slot.close();
        assert_eq!(counter.0.load(Ordering::Relaxed), 1);
        slot.publish(7);
        assert_eq!(next.as_mut().poll(&mut cx), Poll::Ready(None));
    }

    #[test]
    fn close_discards_unread_frame() {
        let slot = Mailbox::default();
        slot.publish(1);
        slot.close();
        assert_eq!(slot.try_take(), None);
    }
}
