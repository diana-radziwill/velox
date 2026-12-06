//! Проверенный CPU framebuffer для 32-битных little-endian Pixman форматов.

use std::io::{self, Write};
use std::path::Path;

const XRGB: u32 = 0x2002_0888;
const ARGB: u32 = 0x2002_8888;
const MAX_PIXELS: usize = 4096 * 2160;

pub(super) struct Framebuffer {
    pub(super) width: u32,
    pub(super) height: u32,
    pixels: Vec<u8>,
}

/// Проверяет stride, формат, площадь и фактически доступные строки до копирования.
fn layout(
    w: u32,
    h: u32,
    stride: u32,
    format: u32,
    len: usize,
) -> Result<(usize, usize), &'static str> {
    let (w, h, stride) = (w as usize, h as usize, stride as usize);
    if !matches!(format, XRGB | ARGB)
        || w == 0
        || h == 0
        || w > 4096
        || h > 4096
        || w * h > MAX_PIXELS
    {
        return Err("неподдерживаемая геометрия или Pixman format");
    }
    let row = w * 4;
    if stride < row || stride > 4096 * 4 || len < (h - 1) * stride + row || len > h * stride {
        return Err("некорректный stride или размер данных");
    }
    Ok((row, stride))
}

impl Framebuffer {
    /// Создаёт плотный BGRA8 буфер без padding; экран непрозрачен.
    pub(super) fn new(
        w: u32,
        h: u32,
        stride: u32,
        format: u32,
        data: &[u8],
    ) -> Result<Self, &'static str> {
        layout(w, h, stride, format, data.len())?;
        let mut frame = Self {
            width: w,
            height: h,
            pixels: vec![0; w as usize * h as usize * 4],
        };
        frame.update([0, 0, w as i32, h as i32], stride, format, data)?;
        Ok(frame)
    }

    /// Проверяет геометрию обновления относительно последнего Scanout.
    pub(super) fn contains(&self, rect: [i32; 4]) -> bool {
        let [x, y, w, h] = rect;
        x >= 0
            && y >= 0
            && w > 0
            && h > 0
            && x.checked_add(w)
                .is_some_and(|right| right as u32 <= self.width)
            && y.checked_add(h)
                .is_some_and(|bottom| bottom as u32 <= self.height)
    }

    /// Не изменяет ни одного пикселя при ошибке границ или длины.
    pub(super) fn update(
        &mut self,
        rect: [i32; 4],
        stride: u32,
        format: u32,
        data: &[u8],
    ) -> Result<(), &'static str> {
        if !self.contains(rect) {
            return Err("прямоугольник за пределами framebuffer");
        }
        let [x, y, w, h] = rect;
        let (row, stride) = layout(w as u32, h as u32, stride, format, data.len())?;
        for iy in 0..h as usize {
            let offset = ((y as usize + iy) * self.width as usize + x as usize) * 4;
            let target = &mut self.pixels[offset..offset + row];
            target.copy_from_slice(&data[iy * stride..iy * stride + row]);
            for pixel in target.chunks_exact_mut(4) {
                pixel[3] = 255;
            }
        }
        Ok(())
    }

    /// Диагностический FNV-1a checksum всех пикселей, не криптографический хэш.
    pub(super) fn checksum(&self) -> u64 {
        self.pixels.iter().fold(0xcbf29ce484222325, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
        })
    }

    /// Записывает кадр как PPM без стороннего кодека; вызывается только по запросу.
    pub(super) fn write_ppm(&self, path: &Path) -> io::Result<()> {
        let mut output = io::BufWriter::new(std::fs::File::create(path)?);
        write!(output, "P6\n{} {}\n255\n", self.width, self.height)?;
        for pixel in self.pixels.chunks_exact(4) {
            output.write_all(&[pixel[2], pixel[1], pixel[0]])?;
        }
        output.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padded_scanout_and_partial_update_preserve_other_pixels() {
        let mut frame =
            Framebuffer::new(1, 2, 8, XRGB, &[1, 2, 3, 0, 9, 9, 9, 9, 4, 5, 6, 0]).unwrap();
        assert_eq!(frame.pixels, [1, 2, 3, 255, 4, 5, 6, 255]);
        frame.update([0, 1, 1, 1], 4, ARGB, &[7, 8, 9, 0]).unwrap();
        assert_eq!(frame.pixels, [1, 2, 3, 255, 7, 8, 9, 255]);
    }

    #[test]
    fn invalid_updates_are_atomic() {
        let mut frame = Framebuffer::new(2, 2, 8, XRGB, &[0; 16]).unwrap();
        let before = frame.checksum();
        for rect in [[-1, 0, 1, 1], [1, 1, 2, 1], [0, 0, i32::MAX, 1]] {
            assert!(frame.update(rect, 4, XRGB, &[1; 4]).is_err());
        }
        assert!(frame.update([0, 0, 2, 2], 8, XRGB, &[1; 9]).is_err());
        assert_eq!(frame.checksum(), before);
        assert!(Framebuffer::new(1, 1, 4, 0, &[0; 4]).is_err());
        assert!(Framebuffer::new(u32::MAX, 1, 4, XRGB, &[0; 4]).is_err());
    }
}
