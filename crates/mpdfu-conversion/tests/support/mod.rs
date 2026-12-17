//! Generated image fixtures for the conversion tests.
//!
//! Every fixture is built in memory from original pixel data; no third-party
//! document, image, or data file is copied into the repository.

#![allow(dead_code)]

use std::io::Cursor;

use image::codecs::bmp::BmpEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::codecs::webp::WebPEncoder;
use image::{ExtendedColorType, ImageEncoder, RgbImage};

/// Create an RGB gradient image with original pixel data.
pub fn rgb_image(width: u32, height: u32, seed: u8) -> RgbImage {
    let mut image = RgbImage::new(width, height);
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        let r = seed.wrapping_add(u8::try_from(x % 256).unwrap_or(0).wrapping_mul(7));
        let g = seed.wrapping_add(u8::try_from(y % 256).unwrap_or(0).wrapping_mul(11));
        let b = seed.wrapping_add(u8::try_from((x + y) % 256).unwrap_or(0));
        *pixel = image::Rgb([r, g, b]);
    }
    image
}

fn raw(image: &RgbImage) -> (Vec<u8>, u32, u32) {
    (image.as_raw().clone(), image.width(), image.height())
}

/// Encode a PNG fixture.
pub fn png_bytes(image: &RgbImage) -> Vec<u8> {
    let (pixels, width, height) = raw(image);
    let mut out = Vec::new();
    let encoder = PngEncoder::new(&mut out);
    let _ = encoder.write_image(&pixels, width, height, ExtendedColorType::Rgb8);
    out
}

/// Encode a JPEG fixture.
pub fn jpeg_bytes(image: &RgbImage) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    let mut encoder = JpegEncoder::new_with_quality(&mut out, 92);
    let _ = encoder.encode_image(&image::DynamicImage::ImageRgb8(image.clone()));
    out.into_inner()
}

/// Encode a BMP fixture.
pub fn bmp_bytes(image: &RgbImage) -> Vec<u8> {
    let (pixels, width, height) = raw(image);
    let mut out = Vec::new();
    let encoder = BmpEncoder::new(&mut out);
    let _ = encoder.write_image(&pixels, width, height, ExtendedColorType::Rgb8);
    out
}

/// Encode a lossless WebP fixture.
pub fn webp_bytes(image: &RgbImage) -> Vec<u8> {
    let (pixels, width, height) = raw(image);
    let mut out = Vec::new();
    let encoder = WebPEncoder::new_lossless(&mut out);
    let _ = encoder.write_image(&pixels, width, height, ExtendedColorType::Rgb8);
    out
}

/// Encode a multi-page TIFF fixture with two distinct pages.
pub fn multipage_tiff_bytes(first: &RgbImage, second: &RgbImage) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    let Ok(mut encoder) = tiff::encoder::TiffEncoder::new(&mut out) else {
        return Vec::new();
    };
    let _ = encoder.write_image::<tiff::encoder::colortype::RGB8>(
        first.width(),
        first.height(),
        first.as_raw(),
    );
    let _ = encoder.write_image::<tiff::encoder::colortype::RGB8>(
        second.width(),
        second.height(),
        second.as_raw(),
    );
    out.into_inner()
}

/// Insert a minimal EXIF APP1 segment with the given orientation (1-8).
pub fn jpeg_with_orientation(image: &RgbImage, orientation: u16) -> Vec<u8> {
    let jpeg = jpeg_bytes(image);
    if jpeg.len() < 4 || jpeg[0] != 0xFF || jpeg[1] != 0xD8 {
        return jpeg;
    }
    // TIFF header (little endian), one IFD entry for tag 0x0112 (Orientation).
    let mut payload = Vec::new();
    payload.extend_from_slice(b"Exif\0\0");
    payload.extend_from_slice(b"II");
    payload.extend_from_slice(&42_u16.to_le_bytes());
    payload.extend_from_slice(&8_u32.to_le_bytes());
    payload.extend_from_slice(&1_u16.to_le_bytes());
    payload.extend_from_slice(&0x0112_u16.to_le_bytes());
    payload.extend_from_slice(&3_u16.to_le_bytes());
    payload.extend_from_slice(&1_u32.to_le_bytes());
    payload.extend_from_slice(&orientation.to_le_bytes());
    payload.extend_from_slice(&0_u16.to_le_bytes()); // next IFD
    payload.extend_from_slice(&0_u32.to_le_bytes()); // value padding

    let segment_len = u16::try_from(payload.len() + 2).unwrap_or(u16::MAX);
    let mut out = Vec::with_capacity(jpeg.len() + payload.len() + 4);
    out.extend_from_slice(&jpeg[..2]);
    out.push(0xFF);
    out.push(0xE1);
    out.extend_from_slice(&segment_len.to_be_bytes());
    out.extend_from_slice(&payload);
    out.extend_from_slice(&jpeg[2..]);
    out
}
