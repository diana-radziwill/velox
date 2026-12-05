//! Обработка только согласованных управляющих сообщений VGP.

use std::io::{self, Read, Write};
use velox_protocol::{
    CLIPBOARD_EXTENSION, DISPLAY_EXTENSION, Frame, LAYOUT_EXTENSION, LAYOUT_SET_EXTENSION, Message, SESSION_EXTENSION,
    SessionStatus, read_frame, write_frame,
};

/// Отвечает на Hello/Ping; новое Hello начинает новую логическую сессию.
pub fn serve(
    port: &mut (impl Read + Write),
    mut on_handshake: impl FnMut(),
    session_status: impl Fn() -> SessionStatus,
    mut clipboard: impl FnMut(Option<Option<String>>) -> Option<String>,
    mut display: impl FnMut(
        Option<velox_protocol::display::DisplayRequest>,
    ) -> Option<velox_protocol::display::DisplayResult>,
    layout: impl Fn() -> Option<velox_protocol::layout::LayoutSnapshot>,
    layout_set: impl Fn(u64) -> bool,
) -> io::Result<()> {
    let mut connected = false;
    loop {
        let frame = read_frame(port)?;
        let message = match frame.message {
            Message::Hello => {
                connected = true;
                Message::HelloAck {
                    agent_version: format!(
                        "{}{}{}{}{}{}",
                        env!("CARGO_PKG_VERSION"),
                        LAYOUT_EXTENSION,
                        LAYOUT_SET_EXTENSION,
                        DISPLAY_EXTENSION,
                        CLIPBOARD_EXTENSION,
                        SESSION_EXTENSION
                    ),
                }
            }
            Message::Ping if connected => Message::Pong,
            Message::SessionStatus if connected => Message::SessionStatusAck(session_status()),
            Message::ClipboardSync(text) if connected => {
                Message::ClipboardState(clipboard(Some(text)))
            }
            Message::LayoutQuery if connected => Message::LayoutState(layout()),
            Message::LayoutSet(target) if connected => {
                Message::LayoutSetAck(target.is_some_and(&layout_set))
            }
            Message::DisplayExchange(request) if connected => {
                Message::DisplayReply(display(request))
            }
            Message::ClipboardOff if connected => {
                clipboard(None);
                Message::ClipboardOff
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "ожидался Hello или Ping после handshake",
                ));
            }
        };
        let handshake = matches!(&message, Message::HelloAck { .. });
        write_frame(
            port,
            &Frame {
                request_id: frame.request_id,
                message,
            },
        )?;
        if handshake {
            on_handshake();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct MockPort {
        input: Cursor<Vec<u8>>,
        output: Vec<u8>,
    }

    impl Read for MockPort {
        fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
            self.input.read(data)
        }
    }

    impl Write for MockPort {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.output.write(data)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn handshake_and_ping_echo_request_ids() {
        let mut input = Vec::new();
        for (request_id, message) in [
            (1, Message::Hello),
            (2, Message::Ping),
            (3, Message::SessionStatus),
            (4, Message::LayoutQuery),
        ] {
            write_frame(
                &mut input,
                &Frame {
                    request_id,
                    message,
                },
            )
            .unwrap();
        }
        let mut port = MockPort {
            input: Cursor::new(input),
            output: Vec::new(),
        };
        assert_eq!(
            serve(
                &mut port,
                || {},
                || SessionStatus::Waiting,
                |_| None,
                |_| None,
                || None,
                |_| false
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::UnexpectedEof
        );
        let mut output = port.output.as_slice();
        assert_eq!(
            read_frame(&mut output).unwrap(),
            Frame {
                request_id: 1,
                message: Message::HelloAck {
                    agent_version: format!(
                        "{}{}{}{}{}{}",
                        env!("CARGO_PKG_VERSION"),
                        LAYOUT_EXTENSION,
                        LAYOUT_SET_EXTENSION,
                        DISPLAY_EXTENSION,
                        CLIPBOARD_EXTENSION,
                        SESSION_EXTENSION
                    ),
                },
            }
        );
        assert_eq!(
            read_frame(&mut output).unwrap(),
            Frame {
                request_id: 2,
                message: Message::Pong,
            }
        );
        assert_eq!(
            read_frame(&mut output).unwrap(),
            Frame {
                request_id: 3,
                message: Message::SessionStatusAck(SessionStatus::Waiting),
            }
        );
        assert_eq!(
            read_frame(&mut output).unwrap(),
            Frame {
                request_id: 4,
                message: Message::LayoutState(None),
            }
        );
        assert!(output.is_empty());
    }

    #[test]
    fn ping_without_handshake_is_rejected() {
        let mut input = Vec::new();
        write_frame(
            &mut input,
            &Frame {
                request_id: 9,
                message: Message::Ping,
            },
        )
        .unwrap();
        let mut port = MockPort {
            input: Cursor::new(input),
            output: Vec::new(),
        };
        assert_eq!(
            serve(
                &mut port,
                || {},
                || SessionStatus::Waiting,
                |_| None,
                |_| None,
                || None,
                |_| false
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::InvalidData
        );
        assert!(port.output.is_empty());
    }
}
