//! Read-only снимок Windows input locales. HKL — непрозрачный идентификатор,
//! не KLID, BCP-47 или XKB layout; сопоставление выполняется отдельно.

/// Максимальное число идентификаторов в одном снимке.
pub const MAX_LAYOUTS: usize = 32;
pub const MAX_LAYOUT_BYTES: usize = (1 + MAX_LAYOUTS) * 8;

/// Активный HKL foreground-потока и список загруженных HKL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutSnapshot {
    pub active: u64,
    pub loaded: Vec<u64>,
}

impl LayoutSnapshot {
    /// Ограничивает размер и отбрасывает нулевые идентификаторы.
    pub fn valid(&self) -> bool {
        self.active != 0
            && (1..=MAX_LAYOUTS).contains(&self.loaded.len())
            && !self.loaded.contains(&0)
    }

    /// Big-endian HKL: сначала активный, затем список без изменения порядка.
    pub(crate) fn encode(&self) -> Option<Vec<u8>> {
        if !self.valid() {
            return None;
        }
        let mut bytes = Vec::with_capacity((1 + self.loaded.len()) * 8);
        for id in std::iter::once(&self.active).chain(self.loaded.iter()) {
            bytes.extend_from_slice(&id.to_be_bytes());
        }
        Some(bytes)
    }

    /// Отклоняет повреждённые или слишком длинные снимки.
    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        let (chunks, remainder) = bytes.as_chunks::<8>();
        if !(16..=MAX_LAYOUT_BYTES).contains(&bytes.len()) || !remainder.is_empty() {
            return None;
        }
        let mut values = chunks.iter().copied().map(u64::from_be_bytes);
        let result = Self {
            active: values.next()?,
            loaded: values.collect(),
        };
        result.valid().then_some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Frame, Message, read_frame, write_frame};

    #[test]
    fn layout_frames_preserve_ids_and_order() {
        let value = LayoutSnapshot {
            active: 0x0419_0419,
            loaded: vec![0x0409_0409, 0x0419_0419, 0x0000_0000_f002_0409],
        };
        for message in [
            Message::LayoutQuery,
            Message::LayoutSet(None),
            Message::LayoutSet(Some(0x0419_0419)),
            Message::LayoutSetAck(true),
            Message::LayoutSetAck(false),
            Message::LayoutState(None),
            Message::LayoutState(Some(value.clone())),
        ] {
            let frame = Frame {
                request_id: 7,
                message,
            };
            let mut data = Vec::new();
            write_frame(&mut data, &frame).unwrap();
            assert_eq!(read_frame(&mut data.as_slice()).unwrap(), frame);
        }
    }

    #[test]
    fn invalid_layouts_are_rejected() {
        for value in [
            LayoutSnapshot {
                active: 0,
                loaded: vec![1],
            },
            LayoutSnapshot {
                active: 1,
                loaded: vec![],
            },
            LayoutSnapshot {
                active: 1,
                loaded: vec![1; MAX_LAYOUTS + 1],
            },
            LayoutSnapshot {
                active: 1,
                loaded: vec![0],
            },
        ] {
            assert!(value.encode().is_none());
        }
        assert!(
            write_frame(
                &mut Vec::new(),
                &Frame {
                    request_id: 7,
                    message: Message::LayoutSet(Some(0)),
                },
            )
            .is_err()
        );
        assert!(LayoutSnapshot::decode(&[0; 17]).is_none());
        assert!(LayoutSnapshot::decode(&[0; 16]).is_none());
    }
}
