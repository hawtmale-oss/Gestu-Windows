//! Fast Windows Imaging Component (WIC) JPEG encoder with automatic pure-Rust fallback.
//!
//! Uses `windowscodecs.dll` (`CLSID_WICImagingFactory` -> `GUID_ContainerFormatJpeg`),
//! which leverages Windows' native SIMD-accelerated JPEG pipeline (~6–12ms at 1080p vs
//! ~45–80ms for scalar pure-Rust encoding). Falls back transparently to
//! `image::codecs::jpeg::JpegEncoder` if COM or WIC returns any error.

use image::ExtendedColorType;
use image::codecs::jpeg::JpegEncoder;
use windows::{
    Win32::{
        Foundation::{HGLOBAL, RPC_E_CHANGED_MODE},
        Graphics::Imaging::{
            CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR,
            GUID_WICPixelFormat24bppRGB, GUID_WICPixelFormat32bppBGR, GUID_WICPixelFormat32bppBGRA,
            IWICBitmapFrameEncode, IWICImagingFactory, WICBitmapEncoderNoCache,
        },
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize, IStream, STATFLAG_NONAME, STATSTG,
                StructuredStorage::{
                    CreateStreamOnHGlobal, GetHGlobalFromStream, IPropertyBag2, PROPBAG2,
                },
            },
            Memory::{GlobalLock, GlobalSize, GlobalUnlock},
            Variant::{VARIANT, VT_R4},
        },
    },
    core::PWSTR,
};

/// RAII COM apartment guard ensuring `CoUninitialize` only runs if this scope
/// incremented the COM refcount, and always AFTER all COM interfaces drop.
struct ComGuard(bool);

impl ComGuard {
    fn init() -> Result<Self, String> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self(true))
        } else if hr == RPC_E_CHANGED_MODE {
            // Thread is already initialized as STA; WIC factory is both-threaded and works safely.
            Ok(Self(false))
        } else {
            Err(format!("CoInitializeEx failed: {hr:?}"))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct GlobalLockGuard(HGLOBAL);

impl Drop for GlobalLockGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = GlobalUnlock(self.0);
        }
    }
}

/// Encode tightly-packed 24-bit RGB pixels (`width * height * 3` bytes) to JPEG using WIC,
/// falling back automatically to `image::codecs::jpeg::JpegEncoder` if WIC fails.
pub fn encode_jpeg_rgb(
    rgb: &[u8],
    width: u32,
    height: u32,
    quality: u8,
) -> Result<Vec<u8>, String> {
    validate_buffer(rgb, width, height, 3)?;
    let q = quality.clamp(1, 100);
    match encode_wic(rgb, width, height, q, false) {
        Ok(bytes) => Ok(bytes),
        Err(_) => fallback_encode_rgb(rgb, width, height, q),
    }
}

/// Encode tightly-packed 32-bit BGRA pixels (`width * height * 4` bytes) to JPEG using WIC,
/// avoiding RGB channel swapping when WIC accepts BGR/BGRA directly. Falls back automatically
/// to `image::codecs::jpeg::JpegEncoder` if WIC fails.
pub fn encode_jpeg_bgra(
    bgra: &[u8],
    width: u32,
    height: u32,
    quality: u8,
) -> Result<Vec<u8>, String> {
    validate_buffer(bgra, width, height, 4)?;
    let q = quality.clamp(1, 100);
    match encode_wic(bgra, width, height, q, true) {
        Ok(bytes) => Ok(bytes),
        Err(_) => {
            let n = (width as usize) * (height as usize);
            let mut rgb = vec![0u8; n * 3];
            for (dst, src) in rgb.chunks_exact_mut(3).zip(bgra.chunks_exact(4)) {
                dst[0] = src[2];
                dst[1] = src[1];
                dst[2] = src[0];
            }
            fallback_encode_rgb(&rgb, width, height, q)
        }
    }
}

fn validate_buffer(
    pixels: &[u8],
    width: u32,
    height: u32,
    bytes_per_pixel: usize,
) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err("Invalid image dimensions for JPEG encoding".into());
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(bytes_per_pixel))
        .ok_or_else(|| "Image dimensions overflow buffer size".to_string())?;
    if pixels.len() != expected {
        return Err(format!(
            "Invalid pixel buffer length: expected {expected} bytes for {width}x{height}x{bytes_per_pixel}, got {}",
            pixels.len()
        ));
    }
    Ok(())
}

fn encode_wic(
    pixels: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    input_is_bgra: bool,
) -> Result<Vec<u8>, String> {
    // Declare ComGuard BEFORE entering `encode_wic_inner` so every COM object is
    // strictly released before `CoUninitialize()` runs.
    let _com = ComGuard::init()?;
    encode_wic_inner(pixels, width, height, quality, input_is_bgra)
}

fn encode_wic_inner(
    pixels: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    input_is_bgra: bool,
) -> Result<Vec<u8>, String> {
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("WIC factory creation failed: {e}"))?;

        let stream: IStream = CreateStreamOnHGlobal(HGLOBAL::default(), true)
            .map_err(|e| format!("CreateStreamOnHGlobal failed: {e}"))?;

        {
            let encoder = factory
                .CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())
                .map_err(|e| format!("WIC CreateEncoder(JPEG) failed: {e}"))?;
            encoder
                .Initialize(&stream, WICBitmapEncoderNoCache)
                .map_err(|e| format!("WIC encoder Initialize failed: {e}"))?;

            let mut frame: Option<IWICBitmapFrameEncode> = None;
            let mut props: Option<IPropertyBag2> = None;
            encoder
                .CreateNewFrame(&mut frame, &mut props)
                .map_err(|e| format!("WIC CreateNewFrame failed: {e}"))?;
            let frame = frame.ok_or_else(|| "WIC CreateNewFrame returned null".to_string())?;

            if let Some(ref bag) = props {
                let mut prop_name: Vec<u16> = "ImageQuality\0".encode_utf16().collect();
                let pb = PROPBAG2 {
                    pstrName: PWSTR(prop_name.as_mut_ptr()),
                    ..Default::default()
                };
                let mut var = VARIANT::default();
                {
                    let inner = &mut *var.Anonymous.Anonymous;
                    inner.vt = VT_R4;
                    inner.Anonymous.fltVal = f32::from(quality) / 100.0;
                }
                // Best-effort quality property; failure here should not abort encoding.
                let _ = bag.Write(1, &pb, &var);
            }

            frame
                .Initialize(props.as_ref())
                .map_err(|e| format!("WIC frame Initialize failed: {e}"))?;
            frame
                .SetSize(width, height)
                .map_err(|e| format!("WIC frame SetSize failed: {e}"))?;

            let mut negotiated = if input_is_bgra {
                GUID_WICPixelFormat32bppBGR
            } else {
                GUID_WICPixelFormat24bppRGB
            };
            frame
                .SetPixelFormat(&mut negotiated)
                .map_err(|e| format!("WIC frame SetPixelFormat failed: {e}"))?;

            write_negotiated_pixels(&frame, pixels, width, height, input_is_bgra, negotiated)?;

            frame
                .Commit()
                .map_err(|e| format!("WIC frame Commit failed: {e}"))?;
            encoder
                .Commit()
                .map_err(|e| format!("WIC encoder Commit failed: {e}"))?;
        }

        let mut stat = STATSTG::default();
        stream
            .Stat(&mut stat, STATFLAG_NONAME)
            .map_err(|e| format!("IStream::Stat failed: {e}"))?;
        let byte_len = usize::try_from(stat.cbSize)
            .map_err(|_| "Encoded JPEG stream exceeds addressable memory".to_string())?;
        if byte_len < 4 {
            return Err("WIC JPEG output unexpectedly empty".into());
        }

        let hglobal = GetHGlobalFromStream(&stream)
            .map_err(|e| format!("GetHGlobalFromStream failed: {e}"))?;
        let alloc_size = GlobalSize(hglobal);
        if alloc_size < byte_len {
            return Err(format!(
                "HGLOBAL backing store ({alloc_size}) smaller than stream size ({byte_len})"
            ));
        }

        let ptr = GlobalLock(hglobal);
        if ptr.is_null() {
            return Err("GlobalLock returned null".into());
        }
        let _unlock = GlobalLockGuard(hglobal);
        let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), byte_len).to_vec();

        if !bytes.starts_with(&[0xFF, 0xD8]) || !bytes.ends_with(&[0xFF, 0xD9]) {
            return Err("WIC output missing JPEG SOI/EOI markers".into());
        }
        Ok(bytes)
    }
}

unsafe fn write_negotiated_pixels(
    frame: &IWICBitmapFrameEncode,
    pixels: &[u8],
    width: u32,
    height: u32,
    input_is_bgra: bool,
    negotiated: windows::core::GUID,
) -> Result<(), String> {
    let stride3 = width
        .checked_mul(3)
        .ok_or_else(|| "JPEG stride overflow".to_string())?;
    let stride4 = width
        .checked_mul(4)
        .ok_or_else(|| "JPEG stride overflow".to_string())?;

    if input_is_bgra {
        if negotiated == GUID_WICPixelFormat32bppBGR || negotiated == GUID_WICPixelFormat32bppBGRA {
            unsafe { frame.WritePixels(height, stride4, pixels) }
                .map_err(|e| format!("WIC WritePixels(32bpp) failed: {e}"))?;
        } else if negotiated == GUID_WICPixelFormat24bppBGR {
            let n = (width as usize) * (height as usize);
            let mut bgr = vec![0u8; n * 3];
            for (dst, src) in bgr.chunks_exact_mut(3).zip(pixels.chunks_exact(4)) {
                dst[0] = src[0];
                dst[1] = src[1];
                dst[2] = src[2];
            }
            unsafe { frame.WritePixels(height, stride3, &bgr) }
                .map_err(|e| format!("WIC WritePixels(24bppBGR) failed: {e}"))?;
        } else if negotiated == GUID_WICPixelFormat24bppRGB {
            let n = (width as usize) * (height as usize);
            let mut rgb = vec![0u8; n * 3];
            for (dst, src) in rgb.chunks_exact_mut(3).zip(pixels.chunks_exact(4)) {
                dst[0] = src[2];
                dst[1] = src[1];
                dst[2] = src[0];
            }
            unsafe { frame.WritePixels(height, stride3, &rgb) }
                .map_err(|e| format!("WIC WritePixels(24bppRGB) failed: {e}"))?;
        } else {
            return Err(format!(
                "Unsupported WIC JPEG pixel format negotiated for BGRA: {negotiated:?}"
            ));
        }
    } else if negotiated == GUID_WICPixelFormat24bppRGB {
        unsafe { frame.WritePixels(height, stride3, pixels) }
            .map_err(|e| format!("WIC WritePixels(24bppRGB) failed: {e}"))?;
    } else if negotiated == GUID_WICPixelFormat24bppBGR {
        let n = (width as usize) * (height as usize);
        let mut bgr = vec![0u8; n * 3];
        for (dst, src) in bgr.chunks_exact_mut(3).zip(pixels.chunks_exact(3)) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
        }
        unsafe { frame.WritePixels(height, stride3, &bgr) }
            .map_err(|e| format!("WIC WritePixels(24bppBGR) failed: {e}"))?;
    } else if negotiated == GUID_WICPixelFormat32bppBGR || negotiated == GUID_WICPixelFormat32bppBGRA
    {
        let n = (width as usize) * (height as usize);
        let mut bgra = vec![255u8; n * 4];
        for (dst, src) in bgra.chunks_exact_mut(4).zip(pixels.chunks_exact(3)) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
        }
        unsafe { frame.WritePixels(height, stride4, &bgra) }
            .map_err(|e| format!("WIC WritePixels(32bpp) failed: {e}"))?;
    } else {
        return Err(format!(
            "Unsupported WIC JPEG pixel format negotiated for RGB: {negotiated:?}"
        ));
    }
    Ok(())
}

fn fallback_encode_rgb(
    rgb: &[u8],
    width: u32,
    height: u32,
    quality: u8,
) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::with_capacity((width as usize * height as usize) / 8);
    JpegEncoder::new_with_quality(&mut bytes, quality)
        .encode(rgb, width, height, ExtendedColorType::Rgb8)
        .map_err(|e| format!("Fallback JPEG encoder failed: {e}"))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn wic_jpeg_encodes_valid_rgb_and_bgra_with_accurate_colors_and_dimensions() {
        let (w, h) = (240u32, 120u32);
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for _y in 0..h {
            for x in 0..w {
                let [r, g, b] = if x < 80 {
                    [235u8, 25, 25]
                } else if x < 160 {
                    [25, 235, 25]
                } else {
                    [25, 25, 235]
                };
                rgb.extend_from_slice(&[r, g, b]);
                bgra.extend_from_slice(&[b, g, r, 255]);
            }
        }

        // Test WIC path directly (not just fallback) AND public entrypoints.
        let wic_rgb = encode_wic(&rgb, w, h, 90, false).expect("WIC RGB encode must succeed");
        let wic_bgra = encode_wic(&bgra, w, h, 90, true).expect("WIC BGRA encode must succeed");
        let pub_rgb = encode_jpeg_rgb(&rgb, w, h, 90).unwrap();
        let pub_bgra = encode_jpeg_bgra(&bgra, w, h, 90).unwrap();

        for (label, bytes) in [
            ("wic_rgb", &wic_rgb),
            ("wic_bgra", &wic_bgra),
            ("pub_rgb", &pub_rgb),
            ("pub_bgra", &pub_bgra),
        ] {
            assert!(
                bytes.starts_with(&[0xFF, 0xD8]),
                "{label}: missing JPEG SOI marker"
            );
            assert!(
                bytes.ends_with(&[0xFF, 0xD9]),
                "{label}: missing JPEG EOI marker"
            );
            let decoded = image::load_from_memory(bytes)
                .unwrap_or_else(|e| panic!("{label}: failed to decode JPEG: {e}"))
                .to_rgb8();
            assert_eq!(decoded.dimensions(), (w, h), "{label}: dimension mismatch");

            // Verify R/G/B channels are not swapped.
            let red = decoded.get_pixel(40, 60).0;
            let green = decoded.get_pixel(120, 60).0;
            let blue = decoded.get_pixel(200, 60).0;
            assert!(
                red[0] > 180 && red[1] < 70 && red[2] < 70,
                "{label}: expected red band, got {red:?}"
            );
            assert!(
                green[1] > 180 && green[0] < 70 && green[2] < 70,
                "{label}: expected green band, got {green:?}"
            );
            assert!(
                blue[2] > 180 && blue[0] < 70 && blue[1] < 70,
                "{label}: expected blue band, got {blue:?}"
            );
        }

        // Validation guards reject invalid dimensions and buffer mismatches.
        assert!(encode_jpeg_rgb(&[], 0, 10, 85).is_err());
        assert!(encode_jpeg_rgb(&[0u8; 10], 10, 10, 85).is_err());
        assert!(encode_jpeg_bgra(&[0u8; 10], 10, 10, 85).is_err());
    }

    #[test]
    fn wic_jpeg_quality_scaling_and_1080p_speed_sanity() {
        let (w, h) = (1920u32, 1080u32);
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let off = (y * w + x) as usize * 4;
                bgra[off] = ((x.wrapping_mul(3) ^ y) & 0xFF) as u8;
                bgra[off + 1] = ((x + y.wrapping_mul(5)) & 0xFF) as u8;
                bgra[off + 2] = ((x ^ (y << 1)) & 0xFF) as u8;
                bgra[off + 3] = 255;
            }
        }

        // Warm up COM/WIC once, then measure a 1080p BGRA encode.
        let low_q = encode_jpeg_bgra(&bgra, w, h, 35).unwrap();
        let t0 = Instant::now();
        let high_q = encode_jpeg_bgra(&bgra, w, h, 90).unwrap();
        let elapsed_ms = t0.elapsed().as_millis();

        assert!(high_q.starts_with(&[0xFF, 0xD8]) && high_q.ends_with(&[0xFF, 0xD9]));
        assert!(
            high_q.len() > low_q.len(),
            "quality 90 ({} B) should exceed quality 35 ({} B)",
            high_q.len(),
            low_q.len()
        );
        assert!(
            elapsed_ms < 500,
            "WIC 1080p JPEG encode took {elapsed_ms}ms (expected sub-500ms even in debug)"
        );
    }
}
