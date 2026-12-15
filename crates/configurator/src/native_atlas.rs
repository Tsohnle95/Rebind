//! Tiny pre-baked bitmap text for the native overlay layer.
//!
//! The atlas is generated at build time from the F01 font. Runtime text is a
//! straight alpha blit into a small RGBA buffer; no CoreText, no font database,
//! no per-value AppKit text views.
#![allow(dead_code)]

use std::collections::HashMap;

use image::{GrayImage, ImageEncoder, Rgba, RgbaImage};
use serde::Deserialize;

#[derive(Deserialize)]
struct Meta {
    ascent: i32,
    cell_w: u32,
    cell_h: u32,
    #[allow(dead_code)]
    cols: u32,
    offset_x: i32,
    offset_y: i32,
    glyphs: HashMap<String, Glyph>,
}

#[derive(Deserialize)]
struct Glyph {
    col: u32,
    row: u32,
    advance: f32,
}

pub struct Atlas {
    meta: Meta,
    pixels: GrayImage,
}

impl Atlas {
    pub fn new(png: &[u8], json: &[u8]) -> Result<Self, String> {
        let meta: Meta = serde_json::from_slice(json).map_err(|error| error.to_string())?;
        let pixels = image::load_from_memory_with_format(png, image::ImageFormat::Png)
            .map_err(|error| error.to_string())?
            .to_luma8();
        Ok(Self { meta, pixels })
    }

    pub fn width(&self, text: &str) -> u32 {
        let mut width = 0.0;
        for ch in text.chars() {
            if let Some(glyph) = self.meta.glyphs.get(&ch.to_string()) {
                width += glyph.advance;
            } else {
                width += self.meta.cell_w as f32 * 0.5;
            }
        }
        width.ceil() as u32 + 2
    }

    pub fn height(&self) -> u32 {
        self.meta.cell_h
    }

    /// Draw one line, top-aligned at `top`, over an opaque background.
    pub fn draw(
        &self,
        text: &str,
        color: [u8; 3],
        background: [u8; 3],
        top: i32,
        width: u32,
        height: u32,
    ) -> RgbaImage {
        let mut out = RgbaImage::from_pixel(
            width,
            height,
            Rgba([background[0], background[1], background[2], 255]),
        );
        let baseline = top + self.meta.ascent;
        let mut pen_x = 0.0f32;
        for ch in text.chars() {
            let Some(glyph) = self.meta.glyphs.get(&ch.to_string()) else {
                pen_x += self.meta.cell_w as f32 * 0.5;
                continue;
            };
            let sx = glyph.col * self.meta.cell_w;
            let sy = glyph.row * self.meta.cell_h;
            for y in 0..self.meta.cell_h {
                for x in 0..self.meta.cell_w {
                    let alpha = self.pixels.get_pixel(sx + x, sy + y)[0];
                    if alpha == 0 {
                        continue;
                    }
                    let dx = pen_x as i32 - self.meta.offset_x + x as i32;
                    let dy = baseline - self.meta.offset_y + y as i32;
                    if dx < 0 || dy < 0 || dx >= width as i32 || dy >= height as i32 {
                        continue;
                    }
                    let pixel = out.get_pixel_mut(dx as u32, dy as u32);
                    let a = u16::from(alpha);
                    let inv = 255 - a;
                    pixel.0[0] =
                        ((u16::from(color[0]) * a + u16::from(pixel.0[0]) * inv) / 255) as u8;
                    pixel.0[1] =
                        ((u16::from(color[1]) * a + u16::from(pixel.0[1]) * inv) / 255) as u8;
                    pixel.0[2] =
                        ((u16::from(color[2]) * a + u16::from(pixel.0[2]) * inv) / 255) as u8;
                    pixel.0[3] = 255;
                }
            }
            pen_x += glyph.advance;
        }
        out
    }

    /// Draw one line with transparent background (colored glyphs, alpha retained).
    pub fn draw_transparent(
        &self,
        text: &str,
        color: [u8; 3],
        top: i32,
        width: u32,
        height: u32,
    ) -> RgbaImage {
        let mut out = RgbaImage::from_pixel(width, height, Rgba([0, 0, 0, 0]));
        let baseline = top + self.meta.ascent;
        let mut pen_x = 0.0f32;
        for ch in text.chars() {
            let Some(glyph) = self.meta.glyphs.get(&ch.to_string()) else {
                pen_x += self.meta.cell_w as f32 * 0.5;
                continue;
            };
            let sx = glyph.col * self.meta.cell_w;
            let sy = glyph.row * self.meta.cell_h;
            for y in 0..self.meta.cell_h {
                for x in 0..self.meta.cell_w {
                    let alpha = self.pixels.get_pixel(sx + x, sy + y)[0];
                    if alpha == 0 {
                        continue;
                    }
                    let dx = pen_x as i32 - self.meta.offset_x + x as i32;
                    let dy = baseline - self.meta.offset_y + y as i32;
                    if dx < 0 || dy < 0 || dx >= width as i32 || dy >= height as i32 {
                        continue;
                    }
                    let pixel = out.get_pixel_mut(dx as u32, dy as u32);
                    let a = u16::from(alpha);
                    pixel.0 = [
                        (u16::from(color[0]) * a / 255) as u8,
                        (u16::from(color[1]) * a / 255) as u8,
                        (u16::from(color[2]) * a / 255) as u8,
                        alpha,
                    ];
                }
            }
            pen_x += glyph.advance;
        }
        out
    }

    pub fn to_png(image: &RgbaImage) -> Result<Vec<u8>, String> {
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(
                image.as_raw(),
                image.width(),
                image.height(),
                image::ExtendedColorType::Rgba8,
            )
            .map_err(|error| error.to_string())?;
        Ok(bytes)
    }
}
