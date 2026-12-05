//! Обработка только согласованных управляющих сообщений VGP.

use std::io::{self, Read, Write};
use velox_protocol::{Frame, Message, read_frame, write_frame};

/// Отвечает на Hello/Ping; новое Hello начинает новую логическую сессию.
pub fn serve(port: &mut (impl Read + Write), mut on_handshake: impl FnMut()) -> io::Result<()> {
    let mut connected = false;
    loop {
        let frame = read_frame(port)?;
        let message = match frame.message {
            Message::Hello => {
                connected = true;
                Message::HelloAck {
                    agent_version: env!("CARGO_PKG_VERSION").into(),
                }
            }
            Message::Ping if connected => Message::Pong,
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
        for (request_id, message) in [(1, Message::Hello), (2, Message::Ping)] {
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
            serve(&mut port, || {}).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        let mut output = port.output.as_slice();
        assert_eq!(
            read_frame(&mut output).unwrap(),
            Frame {
                request_id: 1,
                message: Message::HelloAck {
                    agent_version: env!("CARGO_PKG_VERSION").into(),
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
            serve(&mut port, || {}).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(port.output.is_empty());
    }
}
