//! Draws text and simple shapes into memory, for screens without a browser.
use fontdue::{Font, FontSettings};
use std::sync::LazyLock;

fn font(data: &[u8]) -> Font {
    Font::from_bytes(data, FontSettings::default()).expect("the built-in font is valid")
}
pub static REGULAR: LazyLock<Font> = LazyLock::new(|| font(include_bytes!("../assets/B612-Regular.otf")));
pub static BOLD: LazyLock<Font> = LazyLock::new(|| font(include_bytes!("../assets/B612-Bold.otf")));

/// Opaque pixels, 0xAARRGGBB.
pub struct Canvas {
    pub width: usize,
    pub pixels: Vec<u32>,
}

/// A colour that changes from one point to another.
pub struct Gradient<'a> {
    pub from: (f32, f32),
    pub to: (f32, f32),
    pub stops: &'a [(f32, u32)],
}

impl Gradient<'_> {
    fn at(&self, x: f32, y: f32) -> u32 {
        let (dx, dy) = (self.to.0 - self.from.0, self.to.1 - self.from.1);
        let t = ((x - self.from.0) * dx + (y - self.from.1) * dy) / (dx * dx + dy * dy);
        for pair in self.stops.windows(2) {
            let ((start, a), (end, b)) = (pair[0], pair[1]);
            if t < end {
                return blend(a, b, ((t - start) / (end - start) * 255.0).clamp(0.0, 255.0) as u8);
            }
        }
        self.stops.last().map_or(0, |stop| stop.1)
    }
}

impl Canvas {
    pub fn new(width: usize, height: usize, color: u32) -> Self {
        Self {
            width,
            pixels: vec![color; width * height],
        }
    }

    pub fn fill(&mut self, x: f32, y: f32, width: f32, height: f32, color: u32) {
        let (left, right) = (x.round() as usize, ((x + width).round() as usize).min(self.width));
        for row in self
            .pixels
            .chunks_mut(self.width)
            .skip(y.round() as usize)
            .take(height.round() as usize)
        {
            row[left.min(right)..right].fill(color);
        }
    }

    fn mix(&mut self, x: i32, y: i32, color: u32, coverage: u8) {
        if x >= 0 && y >= 0 && (x as usize) < self.width {
            if let Some(pixel) = self.pixels.get_mut(y as usize * self.width + x as usize) {
                *pixel = blend(*pixel, color, coverage);
            }
        }
    }

    /// Returns where the text ends. `spacing` is added after every character.
    pub fn line(&mut self, text: &str, at: (f32, f32), font: &Font, size: f32, spacing: f32, color: u32) -> f32 {
        let (mut x, baseline) = (at.0, at.1.round() as i32);
        for c in text.chars() {
            let (m, bitmap) = font.rasterize(c, size);
            let (left, top) = (x.round() as i32 + m.xmin, baseline - m.ymin - m.height as i32);
            for (i, coverage) in bitmap.iter().enumerate().filter(|(_, c)| **c > 0) {
                self.mix(left + (i % m.width) as i32, top + (i / m.width) as i32, color, *coverage);
            }
            x += m.advance_width + spacing;
        }
        x
    }

    pub fn polygon(&mut self, points: &[(f32, f32)], paint: &Gradient) {
        const FINE: i32 = 4;
        let inside = |x: f32, y: f32| {
            let mut inside = false;
            for (i, a) in points.iter().enumerate() {
                let b = points[(i + 1) % points.len()];
                if (a.1 > y) != (b.1 > y) && x < (b.0 - a.0) * (y - a.1) / (b.1 - a.1) + a.0 {
                    inside = !inside;
                }
            }
            inside
        };
        let ends = |pick: fn(&(f32, f32)) -> f32| {
            let all = || points.iter().map(pick);
            (
                all().fold(f32::MAX, f32::min).floor() as i32,
                all().fold(f32::MIN, f32::max).ceil() as i32,
            )
        };
        let ((left, right), (top, bottom)) = (ends(|p| p.0), ends(|p| p.1));
        for y in top..bottom {
            for x in left..right {
                let step = |i: i32| (i as f32 + 0.5) / FINE as f32;
                let hits = (0..FINE * FINE)
                    .filter(|i| inside(x as f32 + step(i % FINE), y as f32 + step(i / FINE)))
                    .count();
                if hits > 0 {
                    let coverage = (hits * 255 / (FINE * FINE) as usize) as u8;
                    self.mix(x, y, paint.at(x as f32 + 0.5, y as f32 + 0.5), coverage);
                }
            }
        }
    }
}

pub fn width(text: &str, font: &Font, size: f32) -> f32 {
    text.chars().map(|c| font.metrics(c, size).advance_width).sum()
}

fn blend(back: u32, front: u32, coverage: u8) -> u32 {
    let mix = |shift: u32| {
        let (b, f, c) = (back >> shift & 255, front >> shift & 255, u32::from(coverage));
        ((b * (255 - c) + f * c) / 255) << shift
    };
    0xFF00_0000 | mix(16) | mix(8) | mix(0)
}
