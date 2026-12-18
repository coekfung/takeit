use std::borrow::Cow;
use std::fs::{self, File};
use std::io::{BufWriter, ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use arboard::{Clipboard, ImageData};
use chrono::Local;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder};

use crate::capture::{CapturedMonitor, PixelRect};
use crate::config::ImageFormat;

const JPEG_QUALITY: u8 = 90;

pub struct CroppedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub fn crop(monitor: &CapturedMonitor, region: PixelRect) -> Result<CroppedImage> {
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
    let pixel_width = monitor.geometry.pixel_width;
    let pixel_height = monitor.geometry.pixel_height;
    if end_x > pixel_width || end_y > pixel_height {
        bail!("crop region {region:?} exceeds monitor {pixel_width}x{pixel_height}");
    }

    let expected_len = pixel_width as usize * pixel_height as usize * 4;
    if monitor.rgba.len() != expected_len {
        bail!(
            "monitor buffer size {} does not match {pixel_width}x{pixel_height} RGBA",
            monitor.rgba.len(),
        );
    }

    let src_stride = pixel_width as usize * 4;
    let dst_stride = region.width as usize * 4;
    let x_byte = region.x as usize * 4;
    let mut rgba = Vec::with_capacity(dst_stride * region.height as usize);
    for row in region.y..end_y {
        let start = row as usize * src_stride + x_byte;
        rgba.extend_from_slice(&monitor.rgba[start..start + dst_stride]);
    }

    Ok(CroppedImage {
        width: region.width,
        height: region.height,
        rgba,
    })
}

pub fn copy_to_clipboard(image: &CroppedImage) -> Result<()> {
    let mut clipboard = Clipboard::new().context("failed to access system clipboard")?;
    clipboard
        .set_image(ImageData {
            width: image.width as usize,
            height: image.height as usize,
            bytes: Cow::Borrowed(&image.rgba),
        })
        .context("failed to copy screenshot to clipboard")
}

pub fn save_to_dir(image: &CroppedImage, dir: &Path, format: ImageFormat) -> Result<PathBuf> {
    fs::create_dir_all(dir)
        .with_context(|| format!("failed to create screenshots folder {}", dir.display()))?;

    let stem = Local::now().format("takeit_%Y-%m-%d_%H-%M-%S").to_string();
    let ext = match format {
        ImageFormat::Png => "png",
        ImageFormat::Jpg => "jpg",
    };
    let (path, file) = create_output_file(dir, &stem, ext)?;
    if let Err(err) = write_image(image, file, format) {
        let _ = fs::remove_file(&path);
        return Err(err).with_context(|| format!("failed to save screenshot {}", path.display()));
    }
    Ok(path)
}

fn create_output_file(dir: &Path, stem: &str, ext: &str) -> Result<(PathBuf, File)> {
    let mut path = dir.join(format!("{stem}.{ext}"));
    let mut n = 0;
    loop {
        match File::create_new(&path) {
            Ok(file) => return Ok((path, file)),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                n += 1;
                path = dir.join(format!("{stem}_{n}.{ext}"));
            }
            Err(err) => {
                return Err(err).with_context(|| format!("failed to create {}", path.display()));
            }
        }
    }
}

fn write_image(image: &CroppedImage, output: impl Write, format: ImageFormat) -> Result<()> {
    let mut writer = BufWriter::new(output);
    match format {
        ImageFormat::Png => PngEncoder::new(&mut writer)
            .write_image(
                &image.rgba,
                image.width,
                image.height,
                ExtendedColorType::Rgba8,
            )
            .context("failed to encode PNG")?,
        ImageFormat::Jpg => {
            let mut rgb = Vec::with_capacity(image.width as usize * image.height as usize * 3);
            for px in image.rgba.as_chunks::<4>().0 {
                rgb.extend_from_slice(&px[..3]);
            }
            JpegEncoder::new_with_quality(&mut writer, JPEG_QUALITY)
                .write_image(&rgb, image.width, image.height, ExtendedColorType::Rgb8)
                .context("failed to encode JPEG")?;
        }
    }
    writer.flush().context("failed to flush screenshot")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_monitor() -> CapturedMonitor {
        // 4x3 image where each pixel encodes [x, y, 100, 255].
        let mut rgba = Vec::with_capacity(4 * 3 * 4);
        for y in 0..3u8 {
            for x in 0..4u8 {
                rgba.extend_from_slice(&[x, y, 100, 255]);
            }
        }
        CapturedMonitor {
            geometry: crate::capture::MonitorGeometry {
                id: 1,
                x: 0,
                y: 0,
                pixel_width: 4,
                pixel_height: 3,
                scale_factor: 1.0,
            },
            rgba,
        }
    }

    #[test]
    fn reports_buffered_write_failures() {
        let image = CroppedImage {
            width: 1,
            height: 1,
            rgba: vec![255; 4],
        };
        for format in [ImageFormat::Png, ImageFormat::Jpg] {
            assert!(write_image(&image, &mut [][..], format).is_err());
        }
    }

    #[test]
    fn crop_extracts_exact_subregion() {
        let monitor = sample_monitor();
        let cropped = crop(
            &monitor,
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
    fn crop_rejects_out_of_bounds_region() {
        let monitor = sample_monitor();
        assert!(
            crop(
                &monitor,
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
