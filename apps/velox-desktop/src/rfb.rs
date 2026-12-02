//! Минимальный локальный RFB 3.8 transport для встроенного GPUI Viewer.
//!
//! Поддерживает только Unix sockets, None security, Raw 32-bit pixel data
//! и DesktopSize. Кодирование PNG временное: это не финальный zero-copy путь.
//! Сетевые подключения и удалённую аутентификацию намеренно не поддерживаем.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TrySendError};
use std::thread;
use std::time::Duration;

/// Максимальная площадь гостевого экрана (предотвращение OOM).
const MAX_PIXELS: usize = 2560 * 1600;
const MAX_NAME: usize = 4096;

/// Готовый кадр для GPUI (PNG, собственные размеры).
pub struct Frame {
    pub width: u16,
    pub height: u16,
    pub png: Vec<u8>,
}

/// События видеосессии от фонового RFB-reader.
pub enum Event {
    Frame(Frame),
    Disconnected(String),
}

/// События ввода, не зависящие от GPUI.
pub enum Input {
    Pointer { buttons: u8, x: u16, y: u16 },
    Key { keysym: u32, down: bool },
}

/// Подключение с управляемым жизненным циклом.
/// Все обращения к Unix-сокету выполняются на отдельных потоках.
pub struct Viewer {
    events: Receiver<Event>,
    input: Sender<Input>,
    shutdown: UnixStream,
}

impl Viewer {
    /// Выполняет handshake и запускает читатель/писатель RFB.
    ///
    /// Вызывать только в фоне: handshake имеет IO timeout.
    pub fn connect(path: &Path) -> Result<Self, String> {
        if !path.is_absolute() {
            return Err("нужен абсолютный путь к локальному VNC-сокету".into());
        }
        let mut socket = UnixStream::connect(path).map_err(|e| e.to_string())?;
        socket
            .set_read_timeout(Some(Duration::from_secs(8)))
            .map_err(|e| e.to_string())?;
        let (width, height) = handshake(&mut socket).map_err(|e| e.to_string())?;
        socket.set_read_timeout(None).map_err(|e| e.to_string())?;
        let input_socket = socket.try_clone().map_err(|e| e.to_string())?;
        let shutdown = socket.try_clone().map_err(|e| e.to_string())?;
        let (input_tx, input_rx) = mpsc::channel();
        let (events_tx, events_rx) = mpsc::sync_channel(2);
        thread::spawn(move || {
            write_input(input_socket, input_rx);
        });
        thread::spawn(move || {
            if let Err(error) = read_frames_with_size(socket, &events_tx, width, height) {
                let _ = events_tx.try_send(Event::Disconnected(error.to_string()));
            }
        });
        Ok(Self {
            events: events_rx,
            input: input_tx,
            shutdown,
        })
    }

    /// Получает последний готовый кадр без блокировки главного потока.
    pub fn poll(&self) -> Option<Event> {
        let mut result = None;
        while let Ok(event) = self.events.try_recv() {
            result = Some(event);
        }
        result
    }

    /// Направляет событие ввода в фоновый поток отправки.
    pub fn send(&self, input: Input) {
        let _ = self.input.send(input);
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        let _ = self.shutdown.shutdown(std::net::Shutdown::Both);
    }
}

/// Read exactly без неограниченного выделения памяти.
fn read_u16(stream: &mut UnixStream) -> io::Result<u16> {
    let mut bytes = [0; 2];
    stream.read_exact(&mut bytes)?;
    Ok(u16::from_be_bytes(bytes))
}

fn read_u32(stream: &mut UnixStream) -> io::Result<u32> {
    let mut bytes = [0; 4];
    stream.read_exact(&mut bytes)?;
    Ok(u32::from_be_bytes(bytes))
}

fn protocol_error(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Инициализирует RFB и запрашивает 32-bit BGRX little-endian Raw encoding.
fn handshake(stream: &mut UnixStream) -> io::Result<(u16, u16)> {
    let mut version = [0u8; 12];
    stream.read_exact(&mut version)?;
    if &version != b"RFB 003.008\n" && &version != b"RFB 003.007\n" {
        return Err(protocol_error("ожидается RFB 3.7/3.8"));
    }
    stream.write_all(b"RFB 003.008\n")?;
    let mut count = [0u8; 1];
    stream.read_exact(&mut count)?;
    if count[0] == 0 {
        return Err(protocol_error("QEMU отклонил RFB security handshake"));
    }
    let mut options = vec![0u8; count[0] as usize];
    stream.read_exact(&mut options)?;
    if !options.contains(&1) {
        return Err(protocol_error("RFB None security недоступен"));
    }
    stream.write_all(&[1])?;
    if read_u32(stream)? != 0 {
        return Err(protocol_error("не удалось подтвердить RFB security"));
    }
    // Shared framebuffer: не отключаем другие подключённые Viewer.
    stream.write_all(&[1])?;
    let width = read_u16(stream)?;
    let height = read_u16(stream)?;
    check_dimensions(width, height)?;
    let mut server_format = [0u8; 16];
    stream.read_exact(&mut server_format)?;
    let name_length = read_u32(stream)? as usize;
    if name_length > MAX_NAME {
        return Err(protocol_error("слишком длинное имя RFB сервера"));
    }
    let mut name = vec![0; name_length];
    stream.read_exact(&mut name)?;

    // SetPixelFormat: BGRX в потоке, RGBA в буфере.
    stream.write_all(&[
        0, 0, 0, 0, // type + padding
        32, 24, 1, 1, // bits per pixel, depth, little endian, truecolor
        0, 255, 0, 255, 0, 255, // color maxima
        16, 8, 0, // red/green/blue shifts
        0, 0, 0, // padding
    ])?;
    // Raw 0 и DesktopSize -223.
    stream.write_all(&[2, 0, 0, 2, 0, 0, 0, 0, 255, 255, 255, 33])?;
    request_frame(stream, width, height, false)?;
    Ok((width, height))
}

fn check_dimensions(width: u16, height: u16) -> io::Result<()> {
    if width == 0 || height == 0 || usize::from(width) * usize::from(height) > MAX_PIXELS {
        return Err(protocol_error("недопустимый размер RFB framebuffer"));
    }
    Ok(())
}

fn request_frame(
    stream: &mut UnixStream,
    width: u16,
    height: u16,
    incremental: bool,
) -> io::Result<()> {
    let mut bytes = [3, u8::from(incremental), 0, 0, 0, 0, 0, 0, 0, 0];
    bytes[6..8].copy_from_slice(&width.to_be_bytes());
    bytes[8..10].copy_from_slice(&height.to_be_bytes());
    stream.write_all(&bytes)
}

/// Вариант чтения с размерами framebuffer из handshake.
fn read_frames_with_size(
    mut stream: UnixStream,
    events: &SyncSender<Event>,
    mut width: u16,
    mut height: u16,
) -> io::Result<()> {
    let mut rgba = vec![0u8; usize::from(width) * usize::from(height) * 4];
    loop {
        let mut message = [0u8; 1];
        stream.read_exact(&mut message)?;
        match message[0] {
            0 => {
                let mut header = [0u8; 3];
                stream.read_exact(&mut header)?;
                let rectangles = u16::from_be_bytes([header[1], header[2]]);
                if rectangles > 2048 {
                    return Err(protocol_error("слишком много RFB rectangles"));
                }
                let mut changed = false;
                for _ in 0..rectangles {
                    let x = read_u16(&mut stream)?;
                    let y = read_u16(&mut stream)?;
                    let rw = read_u16(&mut stream)?;
                    let rh = read_u16(&mut stream)?;
                    let encoding = read_u32(&mut stream)? as i32;
                    if encoding == -223 {
                        check_dimensions(rw, rh)?;
                        width = rw;
                        height = rh;
                        rgba = vec![0; usize::from(width) * usize::from(height) * 4];
                        changed = true;
                        continue;
                    }
                    if encoding != 0 {
                        return Err(protocol_error("неподдерживаемая RFB encoding"));
                    }
                    if u32::from(x) + u32::from(rw) > u32::from(width)
                        || u32::from(y) + u32::from(rh) > u32::from(height)
                    {
                        return Err(protocol_error("rectangle выходит за размеры framebuffer"));
                    }
                    let mut line = vec![0; usize::from(rw) * 4];
                    for row in 0..rh {
                        stream.read_exact(&mut line)?;
                        let offset =
                            (usize::from(y + row) * usize::from(width) + usize::from(x)) * 4;
                        for (pixel, dest) in line
                            .chunks_exact(4)
                            .zip(rgba[offset..offset + line.len()].chunks_exact_mut(4))
                        {
                            dest.copy_from_slice(&[pixel[2], pixel[1], pixel[0], 255]);
                        }
                    }
                    changed = true;
                }
                if changed {
                    // Если GUI отстаёт, пропускаем старый кадр вместо накопления.
                    let png = encode_png(&rgba, width, height)?;
                    match events.try_send(Event::Frame(Frame { width, height, png })) {
                        Ok(()) | Err(TrySendError::Full(_)) => {}
                        Err(TrySendError::Disconnected(_)) => return Ok(()),
                    }
                }
                request_frame(&mut stream, width, height, true)?;
            }
            2 => {} // Bell
            3 => {
                let mut pad = [0; 3];
                stream.read_exact(&mut pad)?;
                let length = read_u32(&mut stream)? as usize;
                if length > 65536 {
                    return Err(protocol_error("слишком длинное сообщение clipboard"));
                }
                let mut discard = vec![0; length];
                stream.read_exact(&mut discard)?;
            }
            _ => return Err(protocol_error("неизвестный ответ RFB сервера")),
        }
    }
}

fn encode_png(rgba: &[u8], width: u16, height: u16) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, u32::from(width), u32::from(height));
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().map_err(io::Error::other)?;
        writer.write_image_data(rgba).map_err(io::Error::other)?;
    }
    Ok(bytes)
}

/// Кодирует движения мыши и X11 keysyms в RFB client messages.
fn write_input(mut stream: UnixStream, inputs: Receiver<Input>) {
    while let Ok(input) = inputs.recv() {
        let packet = match input {
            Input::Pointer { buttons, x, y } => {
                let mut p = vec![5, buttons];
                p.extend(x.to_be_bytes());
                p.extend(y.to_be_bytes());
                p
            }
            Input::Key { keysym, down } => {
                let mut p = vec![4, u8::from(down), 0, 0];
                p.extend(keysym.to_be_bytes());
                p
            }
        };
        if stream.write_all(&packet).is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_too_large_frame() {
        assert!(check_dimensions(4000, 3000).is_err());
    }
    #[test]
    fn png_encoding_round_trip_signature() {
        let bytes = encode_png(&[255, 0, 0, 255], 1, 1).unwrap();
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    }
}
