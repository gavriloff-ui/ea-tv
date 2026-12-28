//! Скриншот экрана плеера через GDI (BitBlt) — для монитора с дашборда.
//!
//! Плеер — fullscreen-киоск поверх всего экрана, поэтому снимаем область
//! окна с экранного DC ( BitBlt из GetDC(NULL) ). Это надёжнее PrintWindow
//! для WebView2 (GPU-композинг). Результат — 24-битный BMP, уменьшенный
//! до указанной ширины (nearest neighbour), чтобы весить сотни КБ.

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, DIB_RGB_COLORS,
    GetDIBits, GetDC, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

/// Снять окно `hwnd` и вернуть байты BMP (ширина ≤ `max_width`).
pub fn capture_window_bmp(hwnd: HWND, max_width: u32) -> anyhow::Result<Vec<u8>> {
    unsafe {
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect)?;
        let w = (rect.right - rect.left).max(1) as u32;
        let h = (rect.bottom - rect.top).max(1) as u32;

        let screen = GetDC(None);
        anyhow::ensure!(!screen.is_invalid(), "не удалось получить экран DC");
        let mem = CreateCompatibleDC(Some(screen));
        anyhow::ensure!(!mem.is_invalid(), "не удалось создать DC");
        let bmp = CreateCompatibleBitmap(screen, w as i32, h as i32);
        anyhow::ensure!(!bmp.is_invalid(), "не удалось создать bitmap");
        let old = SelectObject(mem, bmp.into());

        BitBlt(mem, 0, 0, w as i32, h as i32, Some(screen), 0, 0, SRCCOPY)?;

        // Читаем пиксели в 24-битный DIB (сверху вниз).
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: h as i32, // положительная — top-down
                biPlanes: 1,
                biBitCount: 24,
                biCompression: BI_RGB.0 as u32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u8; (w * h * 3) as usize];
        let got = GetDIBits(
            mem,
            bmp,
            0,
            h,
            Some(pixels.as_mut_ptr() as *mut std::ffi::c_void),
            &mut bi,
            DIB_RGB_COLORS,
        );
        anyhow::ensure!(got > 0, "GetDIBits не сработал ({got})");

        // Уборка GDI.
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        let _ = ReleaseDC(None, screen);

        Ok(encode_bmp(&pixels, w, h, max_width))
    }
}

/// Закодировать top-down BGR-буфер в BMP (bottom-up, 24 бит) с уменьшением
/// до `max_width` (выборка каждого step-го пикселя).
fn encode_bmp(src: &[u8], w: u32, h: u32, max_width: u32) -> Vec<u8> {
    let step = (w / max_width.max(1)).max(1);
    let ow = w.div_ceil(step);
    let oh = h.div_ceil(step);
    let row_bytes = ow * 3;
    let row_pad = (4 - row_bytes % 4) % 4;
    let data_size = (row_bytes + row_pad) as usize * oh as usize;

    let mut out = Vec::with_capacity(54 + data_size);
    // BITMAPFILEHEADER
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(54u32 + data_size as u32).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    // BITMAPINFOHEADER
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&ow.to_le_bytes());
    out.extend_from_slice(&oh.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(data_size as u32).to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    let pad = vec![0u8; row_pad as usize];
    // BMP — строки снизу вверх.
    for y in (0..oh).rev() {
        let sy = y * step;
        for x in 0..ow {
            let sx = x * step;
            let i = ((sy * w + sx) * 3) as usize;
            out.extend_from_slice(&src[i..i + 3]); // BGR как есть
        }
        out.extend_from_slice(&pad);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bmp_header_and_size() {
        // 4x2 пикселя, уменьшение до 2 → 2x1.
        let src = vec![0xAAu8; 4 * 2 * 3];
        let bmp = encode_bmp(&src, 4, 2, 2);
        assert_eq!(&bmp[0..2], b"BM");
        assert_eq!(u32::from_le_bytes(bmp[2..6].try_into().unwrap()), bmp.len() as u32);
        assert_eq!(u32::from_le_bytes(bmp[18..22].try_into().unwrap()), 2); // ширина
        assert_eq!(u32::from_le_bytes(bmp[22..26].try_into().unwrap()), 1); // высота
        // 2 пикселя * 3 байта = 6, выравнивание до 8 → +2 паддинга.
        assert_eq!(bmp.len(), 54 + 8);
    }
}