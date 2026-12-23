use std::borrow::Cow;
use std::fs::{self, File};
use std::io::{BufWriter, ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use arboard::{Clipboard, ImageData};
use chrono::Local;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder};
use takeit_capture::CapturedImage;

use crate::config::ImageFormat;

const JPEG_QUALITY: u8 = 90;

pub fn copy_to_clipboard(image: &CapturedImage) -> Result<()> {
    let mut clipboard = Clipboard::new().context("failed to access system clipboard")?;
    clipboard
        .set_image(ImageData {
            width: image.width as usize,
            height: image.height as usize,
            bytes: Cow::Borrowed(&image.rgba),
        })
        .context("failed to copy screenshot to clipboard")
}

pub fn copy_text_to_clipboard(text: &str) -> Result<()> {
    let mut clipboard = Clipboard::new().context("failed to access system clipboard")?;
    clipboard
        .set_text(text)
        .context("failed to copy OCR text to clipboard")
}

pub fn save_to_dir(image: &CapturedImage, dir: &Path, format: ImageFormat) -> Result<PathBuf> {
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

fn write_image(image: &CapturedImage, output: impl Write, format: ImageFormat) -> Result<()> {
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

    #[test]
    fn reports_buffered_write_failures() {
        let image = CapturedImage {
            width: 1,
            height: 1,
            rgba: vec![255; 4],
        };
        for format in [ImageFormat::Png, ImageFormat::Jpg] {
            assert!(write_image(&image, &mut [][..], format).is_err());
        }
    }
}
