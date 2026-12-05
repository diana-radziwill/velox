//! VGP v1: ограниченные типизированные кадры управления гостем.
//! Не зависит от ОС, QEMU, UI и сетевого транспорта.

use std::io::{self, Read, Write};

pub const VERSION: u16 = 1;
pub const PORT_NAME: &str = "org.velox.guest_agent.0";
pub const HEADER_SIZE: usize = 20;
pub const MAX_CLIPBOARD: usize = 8192;
pub const MAX_PAYLOAD: usize = MAX_CLIPBOARD + 1;
const MAX_VERSION: usize = 64;
const MAGIC: [u8; 4] = *b"VGP1";
/// Явный маркер расширения в совместимом HelloAck.
pub const SESSION_EXTENSION: &str = "+session1";
pub const CLIPBOARD_EXTENSION: &str = "+clip1";
pub const DISPLAY_EXTENSION: &str = "+display1";
pub const LAYOUT_EXTENSION: &str = "+layout1";
pub const LAYOUT_SET_EXTENSION: &str = "+layout2";

pub mod clipboard;
pub mod display;
pub mod layout;
use display::{DisplayRequest, DisplayResult};
use layout::{LayoutSnapshot, MAX_LAYOUT_BYTES};

/// Состояние локального канала; не означает разблокированный рабочий стол.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionStatus {
    Unavailable,
    Waiting,
    Connected(u32),
}

/// Сообщения первой версии. Новые возможности требуют явного согласования.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    Hello,
    HelloAck { agent_version: String },
    Ping,
    Pong,
    SessionStatus,
    SessionStatusAck(SessionStatus),
    ClipboardSync(Option<String>),
    ClipboardState(Option<String>),
    ClipboardOff,
    DisplayExchange(Option<DisplayRequest>),
    DisplayReply(Option<DisplayResult>),
    LayoutQuery,
    LayoutState(Option<LayoutSnapshot>),
    LayoutSet(Option<u64>),
    LayoutSetAck(bool),
}

/// Запрос и ответ используют одинаковый ненулевой идентификатор.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub request_id: u32,
    pub message: Message,
}

/// Создаёт ошибку неподдерживаемого или повреждённого кадра.
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "некорректный VGP v1 кадр")
}

/// Разрешает только короткую ASCII-версию агента, без управляющих символов.
fn valid_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= MAX_VERSION
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
}

/// Записывает кадр с big-endian заголовком и строго проверенным payload.
///
/// # Errors
/// Ошибка ввода-вывода или недопустимое сообщение.
pub fn write_frame(writer: &mut impl Write, frame: &Frame) -> io::Result<()> {
    let mut session_body = [0_u8; 5];
    let mut clip_body = Vec::new();
    let mut display_body = [0_u8; 9];
    let layout_body;
    let layout_target;
    let layout_ack;
    let (kind, body): (u32, &[u8]) = match &frame.message {
        Message::Hello => (1, &[]),
        Message::HelloAck { agent_version } if valid_version(agent_version) => {
            (2, agent_version.as_bytes())
        }
        Message::HelloAck { .. } => return Err(invalid()),
        Message::Ping => (3, &[]),
        Message::Pong => (4, &[]),
        Message::SessionStatus => (5, &[]),
        Message::SessionStatusAck(status) => {
            match status {
                SessionStatus::Unavailable => {}
                SessionStatus::Waiting => session_body[0] = 1,
                SessionStatus::Connected(id) if *id != 0 && *id != u32::MAX => {
                    session_body[0] = 2;
                    session_body[1..].copy_from_slice(&id.to_be_bytes());
                }
                SessionStatus::Connected(_) => return Err(invalid()),
            }
            (6, &session_body)
        }
        Message::ClipboardSync(text) | Message::ClipboardState(text) => {
            match text {
                None => clip_body.push(0),
                Some(text) if clipboard::valid(text) => {
                    clip_body.push(1);
                    clip_body.extend_from_slice(text.as_bytes());
                }
                Some(_) => return Err(invalid()),
            }
            (
                if matches!(&frame.message, Message::ClipboardSync(_)) {
                    7
                } else {
                    8
                },
                &clip_body,
            )
        }
        Message::ClipboardOff => (9, &[]),
        Message::DisplayExchange(None) => (10, &[]),
        Message::DisplayReply(None) => (11, &[]),
        Message::DisplayExchange(Some(value)) if value.valid() => {
            display_body[..4].copy_from_slice(&value.serial.to_be_bytes());
            display_body[4..6].copy_from_slice(&value.width.to_be_bytes());
            display_body[6..8].copy_from_slice(&value.height.to_be_bytes());
            display_body[8] = u8::from(value.nearest);
            (10, &display_body)
        }
        Message::DisplayReply(Some(value)) if value.valid() => {
            display_body[..4].copy_from_slice(&value.serial.to_be_bytes());
            display_body[4..6].copy_from_slice(&value.width.to_be_bytes());
            display_body[6..8].copy_from_slice(&value.height.to_be_bytes());
            display_body[8] = value.code;
            (11, &display_body)
        }
        Message::DisplayExchange(_) | Message::DisplayReply(_) => return Err(invalid()),
        Message::LayoutSet(None) => (14, &[]),
        Message::LayoutSet(Some(value)) if *value != 0 => {
            layout_target = value.to_be_bytes();
            (14, &layout_target)
        }
        Message::LayoutSet(Some(_)) => return Err(invalid()),
        Message::LayoutSetAck(value) => {
            layout_ack = [u8::from(*value)];
            (15, &layout_ack)
        }
        Message::LayoutQuery => (12, &[]),
        Message::LayoutState(None) => (13, &[]),
        Message::LayoutState(Some(value)) => {
            layout_body = value.encode().ok_or_else(invalid)?;
            (13, &layout_body)
        }
    };
    if frame.request_id == 0 {
        return Err(invalid());
    }
    let mut header = [0; HEADER_SIZE];
    header[..4].copy_from_slice(&MAGIC);
    header[4..6].copy_from_slice(&VERSION.to_be_bytes());
    header[8..12].copy_from_slice(&kind.to_be_bytes());
    header[12..16].copy_from_slice(&frame.request_id.to_be_bytes());
    header[16..20].copy_from_slice(&(body.len() as u32).to_be_bytes());
    writer.write_all(&header)?;
    writer.write_all(body)?;
    writer.flush()
}

/// Читает ровно один кадр. Размер проверяется до чтения payload.
///
/// # Errors
/// Ошибка чтения, неизвестная версия/тип, размер, флаги или идентификатор.
pub fn read_frame(reader: &mut impl Read) -> io::Result<Frame> {
    let mut header = [0; HEADER_SIZE];
    reader.read_exact(&mut header)?;
    let version = u16::from_be_bytes([header[4], header[5]]);
    let flags = u16::from_be_bytes([header[6], header[7]]);
    let kind = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
    let request_id = u32::from_be_bytes([header[12], header[13], header[14], header[15]]);
    let length = u32::from_be_bytes([header[16], header[17], header[18], header[19]]) as usize;
    if header[..4] != MAGIC
        || version != VERSION
        || flags != 0
        || request_id == 0
        || length > MAX_PAYLOAD
        || !matches!(
            (kind, length),
            (1 | 3 | 4 | 5 | 9 | 12, 0)
                | (2, 1..=MAX_VERSION)
                | (6, 5)
                | (7 | 8, 1..=MAX_PAYLOAD)
                | (10 | 11, 0 | 9)
                | (13, 0 | 16..=MAX_LAYOUT_BYTES)
                | (14, 0 | 8)
                | (15, 1)
        )
    {
        return Err(invalid());
    }
    let mut body = [0; MAX_PAYLOAD];
    reader.read_exact(&mut body[..length])?;
    let message = match kind {
        1 => Message::Hello,
        2 => {
            let agent_version = std::str::from_utf8(&body[..length]).map_err(|_| invalid())?;
            if !valid_version(agent_version) {
                return Err(invalid());
            }
            Message::HelloAck {
                agent_version: agent_version.to_owned(),
            }
        }
        3 => Message::Ping,
        4 => Message::Pong,
        5 => Message::SessionStatus,
        6 => {
            let id = u32::from_be_bytes([body[1], body[2], body[3], body[4]]);
            Message::SessionStatusAck(match (body[0], id) {
                (0, 0) => SessionStatus::Unavailable,
                (1, 0) => SessionStatus::Waiting,
                (2, 1..=0xffff_fffe) => SessionStatus::Connected(id),
                _ => return Err(invalid()),
            })
        }
        7 | 8 => {
            let text = match body[0] {
                0 if length == 1 => None,
                1 => {
                    let text = std::str::from_utf8(&body[1..length]).map_err(|_| invalid())?;
                    if !clipboard::valid(text) {
                        return Err(invalid());
                    }
                    Some(text.to_owned())
                }
                _ => return Err(invalid()),
            };
            if kind == 7 {
                Message::ClipboardSync(text)
            } else {
                Message::ClipboardState(text)
            }
        }
        9 => Message::ClipboardOff,
        14 if length == 0 => Message::LayoutSet(None),
        14 => {
            let value = u64::from_be_bytes(body[..8].try_into().map_err(|_| invalid())?);
            if value == 0 {
                return Err(invalid());
            }
            Message::LayoutSet(Some(value))
        }
        15 if body[0] <= 1 => Message::LayoutSetAck(body[0] == 1),
        12 => Message::LayoutQuery,
        13 if length == 0 => Message::LayoutState(None),
        13 => Message::LayoutState(Some(
            LayoutSnapshot::decode(&body[..length]).ok_or_else(invalid)?,
        )),
        10 if length == 0 => Message::DisplayExchange(None),
        11 if length == 0 => Message::DisplayReply(None),
        10 | 11 => {
            let serial = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
            let width = u16::from_be_bytes([body[4], body[5]]);
            let height = u16::from_be_bytes([body[6], body[7]]);
            if kind == 10 {
                let request = DisplayRequest {
                    serial,
                    width,
                    height,
                    nearest: body[8] == 1,
                };
                if body[8] > 1 || !request.valid() {
                    return Err(invalid());
                }
                Message::DisplayExchange(Some(request))
            } else {
                let result = DisplayResult {
                    serial,
                    width,
                    height,
                    code: body[8],
                };
                if !result.valid() {
                    return Err(invalid());
                }
                Message::DisplayReply(Some(result))
            }
        }
        _ => return Err(invalid()),
    };
    Ok(Frame {
        request_id,
        message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_extension_roundtrip_and_validation() {
        for message in [
            Message::SessionStatus,
            Message::SessionStatusAck(SessionStatus::Unavailable),
            Message::SessionStatusAck(SessionStatus::Waiting),
            Message::SessionStatusAck(SessionStatus::Connected(4)),
        ] {
            let frame = Frame {
                request_id: 7,
                message,
            };
            let mut bytes = Vec::new();
            write_frame(&mut bytes, &frame).unwrap();
            assert_eq!(read_frame(&mut bytes.as_slice()).unwrap(), frame);
        }
        for id in [0, u32::MAX] {
            let frame = Frame {
                request_id: 7,
                message: Message::SessionStatusAck(SessionStatus::Connected(id)),
            };
            assert!(write_frame(&mut Vec::new(), &frame).is_err());
        }
    }

    #[test]
    fn clipboard_frames_are_bounded_and_unicode() {
        for message in [
            Message::ClipboardSync(Some("Привет 🌍\n世界".into())),
            Message::ClipboardState(None),
            Message::ClipboardOff,
        ] {
            let frame = Frame {
                request_id: 8,
                message,
            };
            let mut data = Vec::new();
            write_frame(&mut data, &frame).unwrap();
            assert_eq!(read_frame(&mut data.as_slice()).unwrap(), frame);
        }
        for text in ["a".repeat(MAX_CLIPBOARD + 1), "a\0b".into()] {
            assert!(
                write_frame(
                    &mut Vec::new(),
                    &Frame {
                        request_id: 8,
                        message: Message::ClipboardSync(Some(text)),
                    }
                )
                .is_err()
            );
        }
    }

    #[test]
    fn display_roundtrip_and_bounds() {
        for message in [
            Message::DisplayExchange(Some(DisplayRequest {
                serial: 9,
                width: 1280,
                height: 800,
                nearest: true,
            })),
            Message::DisplayReply(Some(DisplayResult {
                serial: 9,
                width: 1280,
                height: 800,
                code: 1,
            })),
            Message::DisplayReply(None),
        ] {
            let frame = Frame {
                request_id: 1,
                message,
            };
            let mut data = Vec::new();
            write_frame(&mut data, &frame).unwrap();
            assert_eq!(read_frame(&mut data.as_slice()).unwrap(), frame);
        }
        assert!(
            write_frame(
                &mut Vec::new(),
                &Frame {
                    request_id: 1,
                    message: Message::DisplayExchange(Some(DisplayRequest {
                        serial: 9,
                        width: 5000,
                        height: 800,
                        nearest: false
                    }))
                }
            )
            .is_err()
        );
    }

    #[test]
    fn golden_header_and_roundtrip() {
        let frame = Frame {
            request_id: 7,
            message: Message::Ping,
        };
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &frame).unwrap();
        assert_eq!(
            bytes,
            [
                b'V', b'G', b'P', b'1', 0, 1, 0, 0, 0, 0, 0, 3, 0, 0, 0, 7, 0, 0, 0, 0
            ]
        );
        assert_eq!(read_frame(&mut bytes.as_slice()).unwrap(), frame);
    }

    #[test]
    fn concatenated_messages_keep_boundaries() {
        let frames = [
            Frame {
                request_id: 1,
                message: Message::Hello,
            },
            Frame {
                request_id: 1,
                message: Message::HelloAck {
                    agent_version: "0.1.0".into(),
                },
            },
            Frame {
                request_id: 2,
                message: Message::Pong,
            },
        ];
        let mut data = Vec::new();
        for frame in &frames {
            write_frame(&mut data, frame).unwrap();
        }
        let mut reader = data.as_slice();
        for frame in frames {
            assert_eq!(read_frame(&mut reader).unwrap(), frame);
        }
        assert!(reader.is_empty());
    }

    #[test]
    fn rejects_bad_headers_before_payload_read() {
        let mut data = Vec::new();
        write_frame(
            &mut data,
            &Frame {
                request_id: 1,
                message: Message::Hello,
            },
        )
        .unwrap();
        for (index, value) in [(0, 0), (5, 2), (7, 1), (11, 99), (15, 0), (16, 255)] {
            let mut bad = data.clone();
            bad[index] = value;
            assert_eq!(
                read_frame(&mut bad.as_slice()).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
        assert_eq!(
            read_frame(&mut &data[..19]).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn rejects_invalid_version_and_request_id() {
        for frame in [
            Frame {
                request_id: 0,
                message: Message::Ping,
            },
            Frame {
                request_id: 1,
                message: Message::HelloAck {
                    agent_version: "bad\nversion".into(),
                },
            },
            Frame {
                request_id: 1,
                message: Message::HelloAck {
                    agent_version: "x".repeat(65),
                },
            },
        ] {
            let mut bytes = Vec::new();
            assert!(write_frame(&mut bytes, &frame).is_err());
            assert!(bytes.is_empty());
        }
    }
}
