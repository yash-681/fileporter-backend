//! Pictures from Windows itself: program icons, and the previews File
//! Explorer shows for documents and videos.

use std::path::Path;
use std::time::Duration;

use image::{DynamicImage, RgbaImage};
use windows_sys::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HBITMAP,
};

/// `picture` as a PNG that fits in `px` × `px`.
pub fn png(picture: &DynamicImage, px: u32) -> Option<Vec<u8>> {
    let fits = picture.width() <= px && picture.height() <= px;
    let small = if fits {
        picture.clone()
    } else {
        picture.resize(px, px, image::imageops::FilterType::Lanczos3)
    };
    let mut out = std::io::Cursor::new(Vec::new());
    small.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

/// The pixels of a bitmap, top row first, as blue-green-red-alpha.
fn pixels(bitmap: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    // SAFETY: `bitmap` is a live bitmap; the buffer holds width × height
    // pixels of four bytes, which is what the header asks for.
    unsafe {
        let mut about: BITMAP = std::mem::zeroed();
        let size = std::mem::size_of::<BITMAP>() as i32;
        if GetObjectW(bitmap.cast(), size, (&raw mut about).cast()) == 0 {
            return None;
        }
        let (w, h) = (about.bmWidth, about.bmHeight.abs());
        if !(1..=4096).contains(&w) || !(1..=4096).contains(&h) {
            return None;
        }
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top row first
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..std::mem::zeroed()
        };
        let mut data = vec![0u8; w as usize * h as usize * 4];
        let screen = GetDC(std::ptr::null_mut());
        let rows = GetDIBits(
            screen,
            bitmap,
            0,
            h as u32,
            data.as_mut_ptr().cast(),
            &mut info,
            DIB_RGB_COLORS,
        );
        ReleaseDC(std::ptr::null_mut(), screen);
        (rows == h).then_some((w as u32, h as u32, data))
    }
}

/// Blue-green-red-alpha to a picture. `mask` (white = see-through) is used
/// when nothing in the picture has any alpha, as in old icons.
pub(crate) fn picture(
    w: u32,
    h: u32,
    mut data: Vec<u8>,
    mask: Option<&[u8]>,
) -> Option<DynamicImage> {
    let no_alpha = data.chunks_exact(4).all(|p| p[3] == 0);
    for (i, p) in data.chunks_exact_mut(4).enumerate() {
        p.swap(0, 2);
        if no_alpha {
            let clear = mask.and_then(|m| m.get(i * 4)).is_some_and(|v| *v != 0);
            p[3] = if clear { 0 } else { 255 };
        }
    }
    RgbaImage::from_raw(w, h, data).map(DynamicImage::ImageRgba8)
}

/// Icon number `index` of a program, library or `.ico` file.
pub fn icon(file: &str, index: i32, px: u32) -> Option<DynamicImage> {
    use windows_sys::Win32::UI::Shell::SHDefExtractIconW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};
    let file: Vec<u16> = file.encode_utf16().chain([0]).collect();
    let mut icon: HICON = std::ptr::null_mut();
    // SAFETY: `file` is NUL-terminated; the icon and its two bitmaps are ours
    // afterwards and are freed below.
    unsafe {
        let got = SHDefExtractIconW(file.as_ptr(), index, 0, &mut icon, std::ptr::null_mut(), px);
        if got != 0 || icon.is_null() {
            return None;
        }
        let mut info: ICONINFO = std::mem::zeroed();
        let ok = GetIconInfo(icon, &mut info) != 0;
        let out = ok
            .then(|| {
                let (w, h, data) = pixels(info.hbmColor)?;
                let mask = pixels(info.hbmMask).filter(|m| (m.0, m.1) == (w, h));
                picture(w, h, data, mask.as_ref().map(|m| m.2.as_slice()))
            })
            .flatten();
        if ok {
            for b in [info.hbmColor, info.hbmMask] {
                if !b.is_null() {
                    DeleteObject(b.cast());
                }
            }
        }
        DestroyIcon(icon);
        out
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct TimedOut;

/// The preview File Explorer shows for a file, as a PNG, or `None` when it
/// only has an icon for that type. Made by the program that handles the type,
/// so it gets a thread of its own and a limited time.
pub fn preview(file: &Path, px: u32, within: Duration) -> Result<Option<Vec<u8>>, TimedOut> {
    let file = crate::paths::simplified(file).to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use windows::Win32::System::Com::{
            CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED,
        };
        // SAFETY: a fresh thread; undone below on the same thread.
        let ready = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
        let made = ask_shell(&file, px).and_then(|p| png(&p, px));
        if ready {
            // SAFETY: pairs with the successful call above.
            unsafe { CoUninitialize() };
        }
        let _ = tx.send(made);
    });
    rx.recv_timeout(within).map_err(|_| TimedOut)
}

fn ask_shell(file: &Path, px: u32) -> Option<DynamicImage> {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::UI::Shell::{
        IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_THUMBNAILONLY,
    };
    let side = i32::try_from(px).ok()?;
    let name = HSTRING::from(file.as_os_str());
    // SAFETY: plain calls on a thread that is ready for them; the bitmap is
    // ours afterwards and is freed below.
    unsafe {
        let item: IShellItemImageFactory = SHCreateItemFromParsingName(&name, None).ok()?;
        let bitmap = item
            .GetImage(SIZE { cx: side, cy: side }, SIIGBF_THUMBNAILONLY)
            .ok()?;
        let handle: HBITMAP = bitmap.0;
        let out = pixels(handle).and_then(|(w, h, data)| picture(w, h, data, None));
        DeleteObject(handle.cast());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_and_see_through_parts_survive() {
        // One red and one green pixel, blue first; the mask hides the second.
        let data = vec![0, 0, 255, 0, 0, 255, 0, 0];
        let got = picture(2, 1, data.clone(), Some(&[0, 0, 0, 0, 255, 255, 255, 0])).unwrap();
        assert_eq!(got.to_rgba8().into_raw(), [255, 0, 0, 255, 0, 255, 0, 0]);
        // Without a mask everything is solid; with alpha nothing is guessed.
        let solid = picture(2, 1, data, None).unwrap();
        assert_eq!(solid.to_rgba8().into_raw()[7], 255);
        let half = picture(1, 1, vec![1, 2, 3, 128], None).unwrap();
        assert_eq!(half.to_rgba8().into_raw(), [3, 2, 1, 128]);
    }

    #[test]
    fn explorer_gives_a_preview_of_a_picture_and_none_of_a_text_file() {
        let t = tempfile::tempdir().unwrap();
        let bmp = t.path().join("a.png");
        RgbaImage::from_pixel(300, 200, image::Rgba([200, 30, 30, 255]))
            .save(&bmp)
            .unwrap();
        let made = preview(&bmp, 128, Duration::from_secs(20)).unwrap();
        let made = image::load_from_memory(&made.expect("a preview")).unwrap();
        assert!(made.width() <= 128 && made.width() > 32);
        let odd = t.path().join("a.fileporter-unknown");
        std::fs::write(&odd, b"x").unwrap();
        assert_eq!(preview(&odd, 128, Duration::from_secs(20)), Ok(None));
    }
}
