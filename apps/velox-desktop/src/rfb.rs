//! Минимальный локальный RFB 3.8 transport для встроенного GPUI Viewer.
//!
//! Поддерживает только Unix sockets, None security, Raw 32-bit pixel data
//! и DesktopSize. Пиксели передаются без PNG-кодирования.
//! Сетевые подключения и удалённую аутентификацию намеренно не поддерживаем.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Максимальная площадь гостевого экрана (предотвращение OOM).
const MAX_PIXELS: usize = 2560 * 1600;
const MAX_NAME: usize = 4096;
const MAX_SCREENS: usize = 16;

/// RFB SetPixelFormat для BGRX little-endian. Красный бит 16, зелёный 8, синий 0.
const BGRX_PIXEL_FORMAT: [u8; 20] = [
    0, 0, 0, 0, // SetPixelFormat + padding
    32, 24, 0, 1, // bpp, depth, big-endian=0, true-color=1
    0, 255, 0, 255, 0, 255, // максимумы каналов
    16, 8, 0, // red/green/blue shifts
    0, 0, 0, // padding
];

/// Готовый кадр для GPUI (плотный BGRA8, собственные размеры).
pub struct Frame {
    pub width: u16,
    pub height: u16,
    pub bgra: Vec<u8>,
    /// Момент публикации готового кадра из RFB потока.
    pub published_at: Instant,
    /// Время копирования полного framebuffer в опубликованный кадр.
    pub copy_duration: Duration,
}

/// События видеосессии от фонового RFB-reader.
pub enum Event {
    Frame(Frame),
    Disconnected(String),
}

/// События ввода, не зависящие от GPUI.
pub enum Input {
    Pointer {
        buttons: u8,
        x: u16,
        y: u16,
    },
    /// Изменение кнопок не объединяется с движением: нельзя терять клики.
    Button {
        buttons: u8,
        x: u16,
        y: u16,
    },
    Key {
        keysym: u32,
        down: bool,
    },
    /// QEMU ExtendedKeyEvent: физический XT make scancode.
    /// Используется только после подтверждения pseudo-encoding -258.
    ScanKey {
        keysym: u32,
        scancode: u32,
        down: bool,
    },
    /// RFB ExtendedDesktopSize: запрос гостю, не гарантия изменения режима.
    Resize {
        width: u16,
        height: u16,
    },
}

/// Статус последнего запроса разрешения: не равнозначен изменению режима Windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResizeStatus {
    Requested(u16, u16),
    Rejected(u16, u16),
    Applied(u16, u16),
}

/// Счётчики успешных записей в сокет, без хранения содержимого ввода.
#[derive(Default)]
struct KeyboardWrites {
    down: AtomicU64,
    up: AtomicU64,
    errors: AtomicU64,
}

impl KeyboardWrites {
    /// Фиксирует только результат записи, не код клавиши.
    fn record(&self, down: bool, result: &io::Result<()>) {
        let counter = if result.is_err() {
            &self.errors
        } else if down {
            &self.down
        } else {
            &self.up
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

/// Подключение с управляемым жизненным циклом.
/// Все обращения к Unix-сокету выполняются на отдельных потоках.
pub struct Viewer {
    /// Одно место под последний кадр; устаревшие кадры не накапливаются.
    events: Arc<Mutex<Option<Event>>>,
    /// Число RFB обновлений с изменившимися прямоугольниками.
    received_frames: Arc<AtomicU64>,
    resize_status: Arc<Mutex<Option<ResizeStatus>>>,
    /// Сервер подтвердил поддержку QEMU extended keyboard -258.
    extended_keyboard: Arc<std::sync::atomic::AtomicBool>,
    input: Sender<Input>,
    keyboard_writes: Arc<KeyboardWrites>,
    /// Только актуальное движение мыши, без накопления старых позиций.
    pointer: Arc<Mutex<Option<Input>>>,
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
        // Ввод и запросы framebuffer используют единый сериализованный канал записи.
        // Иначе два независимых write_all могут перемешать байты RFB-сообщений.
        let writer = Arc::new(Mutex::new(input_socket));
        let (input_tx, input_rx) = mpsc::channel();
        let pointer = Arc::new(Mutex::new(None));
        let events = Arc::new(Mutex::new(None));
        let producer = Arc::clone(&events);
        let received_frames = Arc::new(AtomicU64::new(0));
        let received_counter = Arc::clone(&received_frames);
        let resize_status = Arc::new(Mutex::new(None));
        let reader_resize_status = Arc::clone(&resize_status);
        let extended_keyboard = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reader_extended_keyboard = Arc::clone(&extended_keyboard);
        let input_writer = Arc::clone(&writer);
        let input_pointer = Arc::clone(&pointer);
        let keyboard_writes = Arc::new(KeyboardWrites::default());
        let writer_stats = Arc::clone(&keyboard_writes);
        thread::spawn(move || {
            write_input(input_writer, input_rx, input_pointer, &writer_stats);
        });
        thread::spawn(move || {
            if let Err(error) = read_frames_with_size(
                socket,
                &writer,
                &producer,
                &received_counter,
                &reader_resize_status,
                &reader_extended_keyboard,
                width,
                height,
            ) {
                publish(&producer, Event::Disconnected(error.to_string()));
            }
        });
        Ok(Self {
            events,
            received_frames,
            resize_status,
            extended_keyboard,
            input: input_tx,
            keyboard_writes,
            pointer,
            shutdown,
        })
    }

    /// Получает последний готовый кадр без блокировки главного потока.
    pub fn poll(&self) -> Option<Event> {
        self.events.lock().ok()?.take()
    }

    /// Возвращает число обновлений, принятых RFB-reader с начала сессии.
    pub fn received_frames(&self) -> u64 {
        self.received_frames.load(Ordering::Relaxed)
    }

    /// Успешные записи down/up и ошибки записи/очереди клавиатуры.
    /// Успех записи не означает подтверждение обработки гостевой ОС.
    pub fn keyboard_writes(&self) -> (u64, u64, u64) {
        (
            self.keyboard_writes.down.load(Ordering::Relaxed),
            self.keyboard_writes.up.load(Ordering::Relaxed),
            self.keyboard_writes.errors.load(Ordering::Relaxed),
        )
    }

    /// Возвращает текущее состояние согласования размера гостевого экрана.
    pub fn resize_status(&self) -> Option<ResizeStatus> {
        *self.resize_status.lock().ok()?
    }

    /// Запрашивает размер у RFB-сервера; только гость вправе применить режим.
    pub fn request_resize(&self, width: u16, height: u16) -> bool {
        if check_dimensions(width, height).is_err() {
            return false;
        }
        if self.input.send(Input::Resize { width, height }).is_err() {
            return false;
        }
        if let Ok(mut status) = self.resize_status.lock() {
            *status = Some(ResizeStatus::Requested(width, height));
        }
        true
    }

    /// Отправляет физическое скан-кодовое нажатие, когда QEMU подтвердил
    /// поддержку расширения. В остальных случаях остаётся стандартный RFB.
    pub fn send_key(&self, keysym: u32, scancode: Option<u32>, down: bool) {
        use std::sync::atomic::Ordering;
        let input = match (self.extended_keyboard.load(Ordering::Acquire), scancode) {
            (true, Some(scancode)) => Input::ScanKey {
                keysym,
                scancode,
                down,
            },
            _ => Input::Key { keysym, down },
        };
        self.send(input);
    }

    /// Возвращает подтверждение QEMU ExtendedKeyEvent от сервера.
    pub fn extended_keyboard_enabled(&self) -> bool {
        self.extended_keyboard.load(Ordering::Acquire)
    }

    /// Направляет событие ввода в фоновый поток отправки.
    pub fn send(&self, input: Input) {
        match input {
            Input::Pointer { .. } => {
                if let Ok(mut latest) = self.pointer.lock() {
                    *latest = Some(input);
                }
            }
            Input::Key { .. } | Input::ScanKey { .. } => {
                if self.input.send(input).is_err() {
                    self.keyboard_writes.errors.fetch_add(1, Ordering::Relaxed);
                }
            }
            Input::Button { .. } | Input::Resize { .. } => {
                let _ = self.input.send(input);
            }
        }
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

/// Сохраняет только последнее событие; блокировка на очень короткое время.
fn publish(slot: &Mutex<Option<Event>>, event: Event) {
    if let Ok(mut latest) = slot.lock() {
        *latest = Some(event);
    }
}

/// Преобразует BGRX в BGRA, сохраняя порядок каналов для GPUI.
fn bgrx_to_bgra(pixel: &[u8]) -> [u8; 4] {
    [pixel[0], pixel[1], pixel[2], 255]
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

    // QEMU выдаёт BGRX little-endian; предыдущий big-endian=1 искажал цвета.
    stream.write_all(&BGRX_PIXEL_FORMAT)?;
    // Raw (0), DesktopSize (-223), ExtendedDesktopSize (-308) и
    // QEMU ExtendedKeyEvent (-258) и LED state (-261). Последний отключает
    // эвристику QEMU, которая иначе сама переключает Caps Lock и Num Lock.
    stream.write_all(&[
        2, 0, 0, 5, 0, 0, 0, 0, 255, 255, 255, 33, 255, 255, 254, 204, 255, 255, 254, 254, 255,
        255, 254, 251,
    ])?;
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
    writer: &Mutex<UnixStream>,
    events: &Mutex<Option<Event>>,
    received_frames: &AtomicU64,
    resize_status: &Mutex<Option<ResizeStatus>>,
    extended_keyboard: &std::sync::atomic::AtomicBool,
    mut width: u16,
    mut height: u16,
) -> io::Result<()> {
    let mut bgra = vec![0u8; usize::from(width) * usize::from(height) * 4];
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
                    if encoding == -261 {
                        // Один байт guest LED mask; не синхронизируем его с Linux.
                        let mut leds = [0u8; 1];
                        stream.read_exact(&mut leds)?;
                        continue;
                    }
                    if encoding == -258 {
                        // Сервер подтвердил расширение, не отправляем
                        // scancode-пакеты раньше этого события.
                        extended_keyboard.store(true, Ordering::Release);
                        continue;
                    }
                    if encoding == -223 {
                        check_dimensions(rw, rh)?;
                        if (width, height) != (rw, rh) {
                            width = rw;
                            height = rh;
                            bgra = vec![0; usize::from(width) * usize::from(height) * 4];
                            changed = true;
                        }
                        update_resize_status(resize_status, width, height, false);
                        continue;
                    }
                    if encoding == -308 {
                        // ExtendedDesktopSize: после rectangle следует 4-байтовый
                        // заголовок и 16 байт на каждый экран.
                        let mut info = [0u8; 4];
                        stream.read_exact(&mut info)?;
                        let screens = usize::from(info[0]);
                        if screens == 0 || screens > MAX_SCREENS {
                            return Err(protocol_error("недопустимое количество экранов RFB"));
                        }
                        let mut descriptions = vec![0u8; screens * 16];
                        stream.read_exact(&mut descriptions)?;
                        if x == 0 && y == 0 {
                            check_dimensions(rw, rh)?;
                            if (width, height) != (rw, rh) {
                                width = rw;
                                height = rh;
                                bgra = vec![0; usize::from(width) * usize::from(height) * 4];
                                changed = true;
                            }
                            update_resize_status(resize_status, width, height, false);
                        } else if x == 1 && y != 0 {
                            update_resize_status(resize_status, width, height, true);
                        }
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
                            .zip(bgra[offset..offset + line.len()].chunks_exact_mut(4))
                        {
                            dest.copy_from_slice(&bgrx_to_bgra(pixel));
                        }
                    }
                    changed = true;
                }
                if changed {
                    // Сохраняем единственный готовый кадр без PNG encode/decode.
                    // В фоне остаётся собственный framebuffer для частичных rect-обновлений.
                    let copy_started = Instant::now();
                    let frame = bgra.clone();
                    let copy_duration = copy_started.elapsed();
                    // Публикация не блокирует рендер-поток; счётчик показывает
                    // все полученные обновления, в том числе заменённые новыми.
                    received_frames.fetch_add(1, Ordering::Relaxed);
                    publish(
                        events,
                        Event::Frame(Frame {
                            width,
                            height,
                            bgra: frame,
                            published_at: Instant::now(),
                            copy_duration,
                        }),
                    );
                }
                let mut output = writer
                    .lock()
                    .map_err(|_| protocol_error("RFB writer недоступен"))?;
                request_frame(&mut output, width, height, true)?;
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

/// Отмечает подтверждённое изменение размера или отказ сервера.
fn update_resize_status(
    slot: &Mutex<Option<ResizeStatus>>,
    width: u16,
    height: u16,
    rejected: bool,
) {
    if let Ok(mut status) = slot.lock() {
        if let Some(ResizeStatus::Requested(request_width, request_height)) = *status {
            if rejected {
                *status = Some(ResizeStatus::Rejected(request_width, request_height));
            } else if (width, height) == (request_width, request_height) {
                *status = Some(ResizeStatus::Applied(width, height));
            }
        }
    }
}

/// Сериализует события ввода в одном потоке; движение мыши не копится в очереди.
fn write_input(
    stream: Arc<Mutex<UnixStream>>,
    inputs: Receiver<Input>,
    pointer: Arc<Mutex<Option<Input>>>,
    keyboard_writes: &KeyboardWrites,
) {
    loop {
        // Отправляем самое свежее положение, а не все промежуточные события.
        if let Some(position) = take_latest_pointer(&pointer) {
            if send_input(&stream, position).is_err() {
                break;
            }
        }
        match inputs.recv_timeout(Duration::from_millis(2)) {
            Ok(command) => {
                // Перед кнопкой или клавишей отправляем последнее движение,
                // чтобы клики соответствовали актуальным координатам.
                if let Some(position) = take_latest_pointer(&pointer) {
                    if send_input(&stream, position).is_err() {
                        break;
                    }
                }
                let key_down = match &command {
                    Input::Key { down, .. } | Input::ScanKey { down, .. } => Some(*down),
                    _ => None,
                };
                let result = send_input(&stream, command);
                if let Some(down) = key_down {
                    keyboard_writes.record(down, &result);
                }
                if let Err(error) = result {
                    eprintln!("Velox Viewer: RFB input writer: {error}");
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

/// Забирает последнее движение без удержания блокировки во время I/O.
fn take_latest_pointer(slot: &Mutex<Option<Input>>) -> Option<Input> {
    slot.lock().ok()?.take()
}

/// Сохраняет границы сообщения RFB при параллельной работе reader/writer.
fn send_input(stream: &Mutex<UnixStream>, input: Input) -> io::Result<()> {
    let packet = encode_input(input);
    let mut output = stream
        .lock()
        .map_err(|_| protocol_error("RFB writer недоступен"))?;
    output.write_all(&packet)
}

/// Преобразует один ввод в сообщение протокола RFB.
fn encode_input(input: Input) -> Vec<u8> {
    match input {
        Input::Pointer { buttons, x, y } | Input::Button { buttons, x, y } => {
            let mut packet = vec![5, buttons];
            packet.extend(x.to_be_bytes());
            packet.extend(y.to_be_bytes());
            packet
        }
        Input::Key { keysym, down } => {
            let mut packet = vec![4, u8::from(down), 0, 0];
            packet.extend(keysym.to_be_bytes());
            packet
        }
        Input::ScanKey {
            keysym,
            scancode,
            down,
        } => {
            let mut packet = vec![255, 0];
            packet.extend(u16::from(down).to_be_bytes());
            packet.extend(keysym.to_be_bytes());
            packet.extend(scancode.to_be_bytes());
            packet
        }
        Input::Resize { width, height } => {
            // Client SetDesktopSize (251), один монитор id 0, origin 0,0.
            let mut packet = vec![251, 0];
            packet.extend(width.to_be_bytes());
            packet.extend(height.to_be_bytes());
            packet.extend([1, 0]); // screens=1, padding
            packet.extend([0; 8]); // screen id, x/y
            packet.extend(width.to_be_bytes());
            packet.extend(height.to_be_bytes());
            packet.extend([0; 4]); // flags
            packet
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn writer_sends_physical_key_pair_and_counts_successful_writes() {
        let (writer, mut peer) = UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let (tx, rx) = mpsc::channel();
        for down in [true, false] {
            tx.send(Input::ScanKey {
                keysym: 0,
                scancode: 0x1e,
                down,
            })
            .unwrap();
        }
        drop(tx);
        let stats = KeyboardWrites::default();
        write_input(
            Arc::new(Mutex::new(writer)),
            rx,
            Arc::new(Mutex::new(None)),
            &stats,
        );
        let mut bytes = [0; 24];
        peer.read_exact(&mut bytes).unwrap();
        assert_eq!(
            bytes,
            [
                255, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 30, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 30
            ]
        );
        assert_eq!(stats.down.load(Ordering::Relaxed), 1);
        assert_eq!(stats.up.load(Ordering::Relaxed), 1);
        assert_eq!(stats.errors.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn coalesces_pointer_motion_to_latest_position() {
        let slot = Mutex::new(None);
        *slot.lock().unwrap() = Some(Input::Pointer {
            buttons: 0,
            x: 10,
            y: 20,
        });
        *slot.lock().unwrap() = Some(Input::Pointer {
            buttons: 0,
            x: 90,
            y: 80,
        });
        assert!(matches!(
            take_latest_pointer(&slot),
            Some(Input::Pointer {
                buttons: 0,
                x: 90,
                y: 80
            })
        ));
        assert!(take_latest_pointer(&slot).is_none());
    }

    #[test]
    fn button_and_keyboard_rfb_packets() {
        assert_eq!(
            encode_input(Input::Button {
                buttons: 1,
                x: 258,
                y: 513
            }),
            [5, 1, 1, 2, 2, 1]
        );
        assert_eq!(
            encode_input(Input::Button {
                buttons: 0,
                x: 258,
                y: 513
            }),
            [5, 0, 1, 2, 2, 1]
        );
        assert_eq!(
            encode_input(Input::Key {
                keysym: 0xff0d,
                down: true
            }),
            [4, 1, 0, 0, 0, 0, 0xff, 0x0d]
        );
    }

    #[test]
    fn qemu_extended_key_event_matches_rfb_specification() {
        assert_eq!(
            encode_input(Input::ScanKey {
                keysym: 0x32,
                scancode: 0x03,
                down: true
            }),
            [255, 0, 0, 1, 0, 0, 0, 0x32, 0, 0, 0, 3]
        );
        assert_eq!(
            encode_input(Input::ScanKey {
                keysym: 0xff09,
                scancode: 0x0f,
                down: false
            }),
            [255, 0, 0, 0, 0, 0, 0xff, 9, 0, 0, 0, 0x0f]
        );
    }

    #[test]
    fn wheel_click_is_rfb_pointer_press_then_release() {
        let press = encode_input(Input::Button {
            buttons: 8,
            x: 300,
            y: 120,
        });
        let release = encode_input(Input::Button {
            buttons: 0,
            x: 300,
            y: 120,
        });
        assert_eq!(press, [5, 8, 1, 44, 0, 120]);
        assert_eq!(release, [5, 0, 1, 44, 0, 120]);
        let horizontal_press = encode_input(Input::Button {
            buttons: 64,
            x: 0,
            y: 0,
        });
        assert_eq!(horizontal_press, [5, 64, 0, 0, 0, 0]);
    }

    #[test]
    fn builds_extended_desktop_resize_request() {
        assert_eq!(
            encode_input(Input::Resize {
                width: 1280,
                height: 800
            }),
            [
                251, 0, 5, 0, 3, 32, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 5, 0, 3, 32, 0, 0, 0, 0
            ]
        );
    }

    #[test]
    fn tracks_resize_confirmation_and_rejection() {
        let slot = Mutex::new(Some(ResizeStatus::Requested(1200, 800)));
        update_resize_status(&slot, 1280, 800, false);
        assert_eq!(
            *slot.lock().unwrap(),
            Some(ResizeStatus::Requested(1200, 800))
        );
        update_resize_status(&slot, 1200, 800, false);
        assert_eq!(
            *slot.lock().unwrap(),
            Some(ResizeStatus::Applied(1200, 800))
        );
        *slot.lock().unwrap() = Some(ResizeStatus::Requested(1600, 900));
        update_resize_status(&slot, 1280, 800, true);
        assert_eq!(
            *slot.lock().unwrap(),
            Some(ResizeStatus::Rejected(1600, 900))
        );
    }

    #[test]
    fn rejects_too_large_frame() {
        assert!(check_dimensions(4000, 3000).is_err());
    }
    #[test]
    fn requests_little_endian_bgrx() {
        assert_eq!(&BGRX_PIXEL_FORMAT[..4], &[0, 0, 0, 0]);
        assert_eq!(&BGRX_PIXEL_FORMAT[4..8], &[32, 24, 0, 1]);
        assert_eq!(&BGRX_PIXEL_FORMAT[14..17], &[16, 8, 0]);
        assert_eq!(BGRX_PIXEL_FORMAT.len(), 20);
    }

    #[test]
    fn pixel_format_matches_bgrx_conversion() {
        // RGB shifts = 16/8/0, little-endian wire bytes = B, G, R, X.
        assert_eq!(&BGRX_PIXEL_FORMAT[8..14], &[0, 255, 0, 255, 0, 255]);
        assert_eq!(&BGRX_PIXEL_FORMAT[14..17], &[16, 8, 0]);
        let rgb = 0x0012_3456u32.to_le_bytes();
        assert_eq!(bgrx_to_bgra(&rgb), [0x56, 0x34, 0x12, 255]);
    }

    #[test]
    fn converts_primary_colors_and_white() {
        assert_eq!(bgrx_to_bgra(&[0, 0, 255, 0]), [0, 0, 255, 255]);
        assert_eq!(bgrx_to_bgra(&[0, 255, 0, 0]), [0, 255, 0, 255]);
        assert_eq!(bgrx_to_bgra(&[255, 0, 0, 0]), [255, 0, 0, 255]);
        assert_eq!(bgrx_to_bgra(&[255, 255, 255, 0]), [255, 255, 255, 255]);
    }

    #[test]
    fn latest_event_replaces_stale_frame() {
        let slot = Mutex::new(None);
        publish(&slot, Event::Disconnected("старое".into()));
        publish(&slot, Event::Disconnected("новое".into()));
        let latest = slot.lock().unwrap().take();
        assert!(matches!(latest, Some(Event::Disconnected(message)) if message == "новое"));
    }
}
