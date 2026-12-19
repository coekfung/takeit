use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow, bail};
use block2::RcBlock;
use objc2::AnyThread;
use objc2::rc::autoreleasepool;
use objc2_core_foundation::{CFRetained, CGRect};
use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayBounds, CGError, CGGetDisplaysWithPoint, CGMainDisplayID,
};
use objc2_core_media::CMSampleBuffer;
use objc2_core_video::{CVPixelBufferGetIOSurface, kCVPixelFormatType_32BGRA};
use objc2_foundation::{NSArray, NSError};
use objc2_io_surface::{IOSurfaceLockOptions, IOSurfaceRef};
use objc2_screen_capture_kit::{
    SCCaptureDynamicRange, SCCaptureResolutionType, SCContentFilter, SCScreenshotManager,
    SCShareableContent, SCStreamConfiguration, SCWindow,
};
use tracing::trace;

use super::app::cursor_location;
use crate::export::CroppedImage;
use crate::geometry::{MonitorGeometry, PixelRect};

type CaptureCallback = Arc<Mutex<Option<Box<dyn FnOnce(Result<CapturedScreen>) + Send>>>>;

/// `IOSurfaceRef` is a kernel-backed CoreFoundation object safe to transfer across threads.
struct SendIOSurface(CFRetained<IOSurfaceRef>);

unsafe impl Send for SendIOSurface {}

pub(super) struct CapturedScreen {
    pub geometry: MonitorGeometry,
    iosurface: SendIOSurface,
}

impl CapturedScreen {
    pub(super) fn iosurface(&self) -> &IOSurfaceRef {
        &self.iosurface.0
    }

    pub(super) fn crop(&self, region: PixelRect) -> Result<CroppedImage> {
        let surface = self.iosurface();
        if surface.bytes_per_element() != 4 {
            bail!(
                "unexpected IOSurface bytes_per_element {}",
                surface.bytes_per_element()
            );
        }
        let status = unsafe { surface.lock(IOSurfaceLockOptions::ReadOnly, std::ptr::null_mut()) };
        if status != 0 {
            bail!("IOSurfaceLock failed with status {status}");
        }
        struct SurfaceUnlock<'a>(&'a IOSurfaceRef);
        impl Drop for SurfaceUnlock<'_> {
            fn drop(&mut self) {
                unsafe {
                    let _ = self
                        .0
                        .unlock(IOSurfaceLockOptions::ReadOnly, std::ptr::null_mut());
                }
            }
        }
        let _unlock = SurfaceUnlock(surface);

        let width = u32::try_from(surface.width()).context("IOSurface width overflow")?;
        let height = u32::try_from(surface.height()).context("IOSurface height overflow")?;
        let stride = surface.bytes_per_row();
        let byte_len = stride
            .checked_mul(height as usize)
            .context("IOSurface byte length overflow")?;
        let src = unsafe {
            std::slice::from_raw_parts(surface.base_address().as_ptr().cast::<u8>(), byte_len)
        };
        crop_bgra_strided(src, stride, width, height, region)
    }
}

pub(super) fn current_display_id() -> CGDirectDisplayID {
    if let Some(pt) = cursor_location() {
        let mut display_id: CGDirectDisplayID = 0;
        let mut count: u32 = 0;
        let err = unsafe { CGGetDisplaysWithPoint(pt, 1, &mut display_id, &mut count) };
        if err == CGError::Success && count > 0 {
            return display_id;
        }
    }
    CGMainDisplayID()
}

pub(super) fn start_capture(
    target_display: CGDirectDisplayID,
    on_done: impl FnOnce(Result<CapturedScreen>) + Send + 'static,
) {
    trace!(target_display, "starting ScreenCaptureKit capture");
    let slot: CaptureCallback = Arc::new(Mutex::new(Some(Box::new(on_done))));
    let content_slot = Arc::clone(&slot);

    let content_block = RcBlock::new(
        move |content_ptr: *mut SCShareableContent, err_ptr: *mut NSError| {
            autoreleasepool(|_| {
                if !err_ptr.is_null() {
                    let msg = unsafe { &*err_ptr }.localizedDescription().to_string();
                    finish(
                        &content_slot,
                        Err(anyhow!("failed to query shareable content: {msg}")),
                    );
                    return;
                }
                if content_ptr.is_null() {
                    finish(
                        &content_slot,
                        Err(anyhow!("SCShareableContent returned null")),
                    );
                    return;
                }

                let content = unsafe { &*content_ptr };
                let displays = unsafe { content.displays() };
                let mut chosen = None;
                for i in 0..displays.count() {
                    let display = displays.objectAtIndex(i);
                    if unsafe { display.displayID() } == target_display {
                        chosen = Some(display);
                        break;
                    }
                }
                let Some(display) = chosen.or_else(|| displays.firstObject()) else {
                    finish(&content_slot, Err(anyhow!("no active displays found")));
                    return;
                };

                let display_id = unsafe { display.displayID() };
                let empty_windows = NSArray::<SCWindow>::new();
                let filter = unsafe {
                    SCContentFilter::initWithDisplay_excludingWindows(
                        SCContentFilter::alloc(),
                        &display,
                        &empty_windows,
                    )
                };
                let info = unsafe { SCShareableContent::infoForFilter(&filter) };
                let info_scale = unsafe { info.pointPixelScale() };
                let scale = if info_scale > 0.0 {
                    f64::from(info_scale)
                } else {
                    1.0
                };

                let bounds = CGDisplayBounds(display_id);
                let req_w = (bounds.size.width.max(1.0) * scale).round().max(1.0) as usize;
                let req_h = (bounds.size.height.max(1.0) * scale).round().max(1.0) as usize;

                let config = unsafe { SCStreamConfiguration::new() };
                unsafe {
                    config.setWidth(req_w);
                    config.setHeight(req_h);
                    config.setPixelFormat(kCVPixelFormatType_32BGRA);
                    config.setShowsCursor(false);
                    config.setCaptureResolution(SCCaptureResolutionType::Best);
                    config.setCaptureDynamicRange(SCCaptureDynamicRange::SDR);
                    config.setShouldBeOpaque(true);
                    config.setScalesToFit(false);
                }

                let sample_slot = Arc::clone(&content_slot);
                let sample_block = RcBlock::new(
                    move |sample_ptr: *mut CMSampleBuffer, err_ptr: *mut NSError| {
                        autoreleasepool(|_| {
                            let result =
                                extract_captured_screen(display_id, bounds, sample_ptr, err_ptr);
                            finish(&sample_slot, result);
                        });
                    },
                );
                unsafe {
                    SCScreenshotManager::captureSampleBufferWithFilter_configuration_completionHandler(
                        &filter,
                        &config,
                        Some(&sample_block),
                    );
                }
            });
        },
    );

    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            false,
            true,
            &content_block,
        );
    }
}

fn finish(slot: &CaptureCallback, result: Result<CapturedScreen>) {
    if let Some(cb) = slot.lock().expect("capture callback poisoned").take() {
        cb(result);
    }
}

fn extract_captured_screen(
    display_id: CGDirectDisplayID,
    bounds: CGRect,
    sample_ptr: *mut CMSampleBuffer,
    err_ptr: *mut NSError,
) -> Result<CapturedScreen> {
    if !err_ptr.is_null() {
        let msg = unsafe { &*err_ptr }.localizedDescription().to_string();
        bail!("ScreenCaptureKit screenshot failed: {msg}");
    }
    if sample_ptr.is_null() {
        bail!("ScreenCaptureKit returned an empty sample buffer");
    }

    let sample = unsafe { &*sample_ptr };
    let image_buffer =
        unsafe { sample.image_buffer() }.context("captured sample buffer missing CVImageBuffer")?;
    let iosurface = CVPixelBufferGetIOSurface(Some(&image_buffer))
        .context("captured frame is not backed by an IOSurface")?;

    let pixel_width = u32::try_from(iosurface.width()).context("IOSurface width overflow")?;
    let pixel_height = u32::try_from(iosurface.height()).context("IOSurface height overflow")?;
    if pixel_width == 0 || pixel_height == 0 {
        bail!("captured IOSurface is empty");
    }
    let scale_factor = pixel_width as f32 / bounds.size.width.max(1.0) as f32;
    trace!(
        id = display_id,
        x = bounds.origin.x,
        y = bounds.origin.y,
        width = bounds.size.width,
        height = bounds.size.height,
        scale_factor,
        pixel_width,
        pixel_height,
        bytes_per_row = iosurface.bytes_per_row(),
        "captured IOSurface"
    );

    Ok(CapturedScreen {
        geometry: MonitorGeometry {
            id: display_id,
            x: bounds.origin.x.round() as i32,
            y: bounds.origin.y.round() as i32,
            pixel_width,
            pixel_height,
            scale_factor,
        },
        iosurface: SendIOSurface(iosurface),
    })
}

fn crop_bgra_strided(
    src: &[u8],
    stride: usize,
    pixel_width: u32,
    pixel_height: u32,
    region: PixelRect,
) -> Result<CroppedImage> {
    if region.width == 0 || region.height == 0 {
        bail!("cannot crop an empty region");
    }
    let end_x = region
        .x
        .checked_add(region.width)
        .context("crop region x overflow")?;
    let end_y = region
        .y
        .checked_add(region.height)
        .context("crop region y overflow")?;
    if end_x > pixel_width || end_y > pixel_height {
        bail!("crop region {region:?} exceeds surface {pixel_width}x{pixel_height}");
    }

    let min_stride = pixel_width as usize * 4;
    if stride < min_stride {
        bail!("IOSurface stride {stride} is smaller than row width {min_stride}");
    }
    let min_len = stride * pixel_height as usize;
    if src.len() < min_len {
        bail!(
            "IOSurface buffer size {} is smaller than {min_len}",
            src.len()
        );
    }

    let row_bytes = region.width as usize * 4;
    let x_byte = region.x as usize * 4;
    let mut rgba = Vec::with_capacity(row_bytes * region.height as usize);
    for row in region.y..end_y {
        let start = row as usize * stride + x_byte;
        for px in src[start..start + row_bytes].as_chunks::<4>().0 {
            rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
        }
    }

    Ok(CroppedImage {
        width: region.width,
        height: region.height,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_bgra_swizzles_and_respects_padded_stride() {
        // 4x3 BGRA image with 4 bytes of row padding (stride = 20).
        let stride = 20;
        let mut buf = vec![0u8; stride * 3];
        for y in 0..3u8 {
            for x in 0..4u8 {
                let offset = y as usize * stride + x as usize * 4;
                // Store [B=100, G=y, R=x, A=0] so RGBA becomes [x, y, 100, 255].
                buf[offset..offset + 4].copy_from_slice(&[100, y, x, 0]);
            }
        }

        let cropped = crop_bgra_strided(
            &buf,
            stride,
            4,
            3,
            PixelRect {
                x: 1,
                y: 1,
                width: 2,
                height: 2,
            },
        )
        .unwrap();

        assert_eq!(cropped.width, 2);
        assert_eq!(cropped.height, 2);
        assert_eq!(
            cropped.rgba,
            vec![
                1, 1, 100, 255, 2, 1, 100, 255, // row 1
                1, 2, 100, 255, 2, 2, 100, 255, // row 2
            ]
        );
    }

    #[test]
    fn crop_bgra_rejects_out_of_bounds_region() {
        let buf = vec![0u8; 4 * 3 * 4];
        assert!(
            crop_bgra_strided(
                &buf,
                16,
                4,
                3,
                PixelRect {
                    x: 3,
                    y: 0,
                    width: 2,
                    height: 1,
                },
            )
            .is_err()
        );
    }
}
