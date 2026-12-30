//! What a screen of the installer contains and how it is drawn. No I/O.
use super::STEPS;
use crate::canvas::{width, Canvas, Gradient, BOLD, REGULAR};
use fontdue::Font;

const GROUND: u32 = 0xFF0B0F14;
const PLATE: u32 = 0xFF202A36;
const EDGE: u32 = 0xFF5F7086;
const STEEL: u32 = 0xFFA9B7C9;
const BRIGHT: u32 = 0xFFF8FAFC;
const SPARK: u32 = 0xFF38BDF8;
const WARN: u32 = 0xFFFFC457;

/// Drawn from top to bottom in the order of the fields.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct View {
    pub serial: Option<String>,
    pub title: String,
    pub warn: bool,
    pub lead: String,
    pub facts: Vec<(&'static str, String)>,
    /// Percent and the current step
    pub progress: Option<(u8, usize)>,
    pub buttons: Vec<&'static str>,
    pub selected: usize,
    /// Fills the screen and replaces everything else.
    pub log: Option<Vec<String>>,
}

/// Coordinates of a display with 1920 x 1080 pixels.
struct Page {
    canvas: Canvas,
    scale: f32,
    left: f32,
    top: f32,
    /// Only measures.
    dry: bool,
}

const LEFT: f32 = 572.0;
const RIGHT: f32 = 1824.0;

impl Page {
    fn fill(&mut self, x: f32, y: f32, width: f32, height: f32, color: u32) {
        if !self.dry {
            let s = self.scale;
            let at = (self.left + x * s, self.top + y * s);
            self.canvas.fill(at.0, at.1, width * s, (height * s).max(1.0), color);
        }
    }

    /// `y` is the top of a line that is `size * 1.4` high.
    fn text(&mut self, text: &str, x: f32, y: f32, font: &Font, size: f32, color: u32) {
        if !self.dry {
            let s = self.scale;
            let baseline = self.top + (y + size * 1.4 / 2.0) * s + font.metrics('H', size * s).height as f32 / 2.0;
            self.canvas.line(text, (self.left + x * s, baseline), font, size * s, 0.0, color);
        }
    }

    fn polygon(&mut self, points: &[(f32, f32)], paint: &Gradient) {
        if !self.dry {
            let place = |p: &(f32, f32)| (self.left + p.0 * self.scale, self.top + p.1 * self.scale);
            let points: Vec<_> = points.iter().map(place).collect();
            let paint = Gradient {
                from: place(&paint.from),
                to: place(&paint.to),
                stops: paint.stops,
            };
            self.canvas.polygon(&points, &paint);
        }
    }

    fn mark(&mut self) {
        const LIGHT: &[(f32, u32)] = &[(0.0, 0xFFF8FAFC), (0.4, 0xFFCBD5E1), (1.0, 0xFF64748B)];
        const DARK: &[(f32, u32)] = &[(0.0, 0xFF64748B), (1.0, 0xFF1E293B)];
        const BLUE: &[(f32, u32)] = &[(0.0, 0xFF38BDF8), (1.0, 0xFF2563EB)];
        const FRAME: &[(f32, u32)] = &[(0.0, 0xFF1E293B), (1.0, 0xFF1E293B)];
        const HEXAGON: [(f32, f32); 6] = [(0., -1.), (0.866, -0.5), (0.866, 0.5), (0., 1.), (-0.866, 0.5), (-0.866, -0.5)];
        let ring = |r: f32| HEXAGON.map(|(x, y)| (x * r, y * r)).to_vec();
        let flat = [(0.0, GROUND), (1.0, GROUND)];
        type Shape<'a> = (Vec<(f32, f32)>, (f32, f32), (f32, f32), &'a [(f32, u32)]);
        let shapes: [Shape; 6] = [
            (ring(123.0), (0., 0.), (1., 1.), FRAME),
            (ring(121.0), (0., 0.), (1., 1.), &flat),
            (
                vec![
                    (0., -102.),
                    (88., -51.),
                    (54., -31.),
                    (0., -62.),
                    (-54., -31.),
                    (-54., 51.),
                    (-88., 31.),
                    (-88., -51.),
                ],
                (-62., -102.),
                (62., 51.),
                LIGHT,
            ),
            (
                vec![
                    (88., -31.),
                    (88., 51.),
                    (0., 102.),
                    (-54., 71.),
                    (-20., 51.),
                    (0., 62.),
                    (54., 31.),
                    (54., -11.),
                ],
                (-54., -31.),
                (88., 102.),
                DARK,
            ),
            (
                vec![(-26., -16.), (32., -16.), (14., 6.), (-26., 6.)],
                (-26., -16.),
                (32., 6.),
                BLUE,
            ),
            (
                vec![(-26., 18.), (-8., 18.), (-8., 36.), (-26., 36.)],
                (-23., 18.),
                (-11., 36.),
                LIGHT,
            ),
        ];
        // 300 wide, with the name below it
        let place = |(x, y): (f32, f32)| (286.0 + x * 300.0 / 224.0, 472.0 + y * 300.0 / 224.0);
        for (points, from, to, stops) in shapes {
            let points: Vec<_> = points.into_iter().map(place).collect();
            let paint = Gradient {
                from: place(from),
                to: place(to),
                stops,
            };
            self.polygon(&points, &paint);
        }
        let spacing = 72.0 * 0.24;
        let mut x = 286.0 - (width("FLK", &BOLD, 72.0) + 2.0 * spacing) / 2.0;
        for letter in ["F", "L", "K"] {
            self.text(letter, x, 648.0, &BOLD, 72.0, BRIGHT);
            x += width(letter, &BOLD, 72.0) + spacing;
        }
        let name = "Ferrum Linux Kiosk";
        self.text(name, 286.0 - width(name, &REGULAR, 19.0) / 2.0, 750.0, &REGULAR, 19.0, STEEL);
    }

    fn keys(&mut self) {
        const HEIGHT: f32 = 40.0;
        let y = 1080.0 - 56.0 - HEIGHT;
        let frame = |page: &mut Self, x: f32, width: f32| {
            page.fill(x, y, width, HEIGHT, EDGE);
            page.fill(x + 2.0, y + 2.0, width - 4.0, HEIGHT - 4.0, GROUND);
        };
        let bright = [(0.0, BRIGHT), (1.0, BRIGHT)];
        for (x, turn) in [(LEFT, 1.0), (LEFT + 54.0, -1.0)] {
            frame(self, x, 44.0);
            let (cx, cy) = (x + 22.0, y + HEIGHT / 2.0);
            let paint = Gradient {
                from: (0.0, 0.0),
                to: (1.0, 1.0),
                stops: &bright,
            };
            let points = [(-9., 0.), (0., -8.), (0., -2.), (9., -2.), (9., 2.), (0., 2.), (0., 8.)];
            self.polygon(&points.map(|(px, py)| (cx + px * turn, cy + py)), &paint);
        }
        self.text("Select", LEFT + 108.0, y + 3.0, &REGULAR, 24.0, STEEL);
        let x = LEFT + 108.0 + width("Select", &REGULAR, 24.0) + 36.0;
        let enter = width("Enter", &BOLD, 24.0) + 28.0;
        frame(self, x, enter);
        self.text("Enter", x + 14.0, y + 3.0, &BOLD, 24.0, BRIGHT);
        self.text("Confirm", x + enter + 10.0, y + 3.0, &REGULAR, 24.0, STEEL);
    }

    /// Returns where the content ends.
    fn content(&mut self, v: &View, mut y: f32) -> f32 {
        if let Some(serial) = &v.serial {
            self.text(serial, LEFT - 8.0, y - 30.0, &BOLD, 148.0, BRIGHT);
            y += 148.0;
        }
        if let Some((percent, current)) = v.progress {
            let number = percent.to_string();
            self.text(&number, LEFT - 8.0, y - 30.0, &BOLD, 148.0, BRIGHT);
            let x = LEFT + 2.0 + width(&number, &BOLD, 148.0);
            self.text("%", x, y + 51.0, &BOLD, 72.0, STEEL);
            y += 148.0 + 34.0;
            self.fill(LEFT, y, RIGHT - LEFT, 28.0, PLATE);
            self.fill(LEFT, y, (RIGHT - LEFT) * f32::from(percent.min(100)) / 100.0, 28.0, SPARK);
            y += 28.0 + 40.0;
            for (i, step) in STEPS.iter().enumerate() {
                let (font, color, state) = match i.cmp(&current) {
                    std::cmp::Ordering::Less => (&REGULAR, STEEL, "done"),
                    std::cmp::Ordering::Equal => (&BOLD, BRIGHT, "running"),
                    std::cmp::Ordering::Greater => (&REGULAR, STEEL, ""),
                };
                self.text(step, LEFT, y + 14.0, font, 30.0, color);
                self.text(state, RIGHT - width(state, &REGULAR, 30.0), y + 14.0, &REGULAR, 30.0, color);
                self.fill(LEFT, y + 70.0, RIGHT - LEFT, 2.0, PLATE);
                y += 72.0;
            }
            let note = "Do not switch the device off, and leave the USB stick plugged in.";
            self.text(note, LEFT, y + 34.0, &REGULAR, 26.0, STEEL);
            y += 34.0 + 36.0;
        }
        // On the last screen the ID and the address come first.
        if v.serial.is_some() {
            y = self.facts(v, y) + 52.0;
        }
        if !v.title.is_empty() {
            self.text(&v.title, LEFT, y - 5.0, &BOLD, 56.0, if v.warn { WARN } else { BRIGHT });
            y += 67.0 + 14.0;
            for line in wrap(&v.lead, &REGULAR, 28.0, 952.0) {
                self.text(&line, LEFT, y, &REGULAR, 28.0, STEEL);
                y += 39.0;
            }
        }
        if v.serial.is_none() {
            y = self.facts(v, y);
        }
        if !v.buttons.is_empty() {
            y += 56.0;
            let mut x = LEFT;
            for (i, label) in v.buttons.iter().enumerate() {
                let (font, back, front) = if i == v.selected {
                    (&BOLD, BRIGHT, GROUND)
                } else {
                    (&REGULAR, PLATE, BRIGHT)
                };
                let full = width(label, font, 30.0) + 2.0 * 46.0;
                self.fill(x, y, full, 84.0, if i == v.selected { BRIGHT } else { EDGE });
                self.fill(x + 2.0, y + 2.0, full - 4.0, 80.0, back);
                self.text(label, x + 46.0, y + 21.0, font, 30.0, front);
                x += full + 20.0;
            }
            y += 84.0;
        }
        y
    }

    fn facts(&mut self, v: &View, mut y: f32) -> f32 {
        if v.facts.is_empty() {
            return y;
        }
        y += 44.0;
        self.fill(LEFT, y, RIGHT - LEFT, 2.0, EDGE);
        y += 2.0;
        for (name, value) in &v.facts {
            self.text(name, LEFT, y + 16.0, &REGULAR, 32.0, STEEL);
            let value = shorten(value, &REGULAR, 32.0, RIGHT - LEFT - 260.0);
            self.text(&value, LEFT + 260.0, y + 16.0, &REGULAR, 32.0, BRIGHT);
            self.fill(LEFT, y + 77.0, RIGHT - LEFT, 2.0, PLATE);
            y += 79.0;
        }
        y
    }
}

impl View {
    /// Returns the pixels, 0xAARRGGBB, and where the content ends.
    pub fn render(&self, width: usize, height: usize) -> (Vec<u32>, f32) {
        let scale = (width as f32 / 1920.0).min(height as f32 / 1080.0);
        let mut page = Page {
            canvas: Canvas::new(width, height, GROUND),
            scale,
            left: (width as f32 - 1920.0 * scale) / 2.0,
            top: (height as f32 - 1080.0 * scale) / 2.0,
            dry: true,
        };
        if let Some(lines) = &self.log {
            page.dry = false;
            for (i, line) in lines.iter().enumerate() {
                let line = shorten(line, &REGULAR, 20.0, 1920.0 - 96.0);
                page.text(&line, 48.0, 36.0 + i as f32 * 28.0, &REGULAR, 20.0, STEEL);
            }
            page.text("Press any key to go back", 48.0, 1020.0, &BOLD, 24.0, BRIGHT);
            return (page.canvas.pixels, height as f32);
        }
        let content = page.content(self, 0.0);
        let start = (1080.0 - content) / 2.0;
        page.dry = false;
        page.mark();
        let end = page.content(self, start);
        // The keys need the lowest 96 pixels.
        let limit = if self.buttons.is_empty() { end } else { end + 110.0 };
        if !self.buttons.is_empty() {
            page.keys();
        }
        let bottom = if start < 0.0 { f32::MAX } else { page.top + limit * scale };
        (page.canvas.pixels, bottom)
    }

    /// For a device without a framebuffer
    pub fn text(&self) -> String {
        let mut out = String::from("FLK - Ferrum Linux Kiosk\r\n\r\n");
        if let Some(lines) = &self.log {
            return lines.join("\r\n");
        }
        if let Some(serial) = &self.serial {
            out += &format!("  {serial}\r\n\r\n");
        }
        if let Some((percent, step)) = self.progress {
            out += &format!("  {percent} %  {}\r\n\r\n", STEPS[step]);
        }
        out += &format!("  {}\r\n  {}\r\n\r\n", self.title, self.lead);
        for (name, value) in &self.facts {
            out += &format!("  {name:<14}{value}\r\n");
        }
        out += "\r\n";
        for (i, label) in self.buttons.iter().enumerate() {
            let (open, close) = if i == self.selected {
                ("\x1b[7m[ ", " ]\x1b[0m")
            } else {
                ("  ", "  ")
            };
            out += &format!("  {open}{label}{close}");
        }
        out + "\r\n"
    }
}

fn wrap(text: &str, font: &Font, size: f32, limit: f32) -> Vec<String> {
    let mut lines: Vec<String> = vec![];
    for word in text.split_whitespace() {
        match lines.last_mut() {
            Some(line) if width(&format!("{line} {word}"), font, size) <= limit => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(word.into()),
        }
    }
    lines
}

fn shorten(text: &str, font: &Font, size: f32, limit: f32) -> String {
    let mut used = 0.0;
    text.chars()
        .take_while(|c| {
            used += font.metrics(*c, size).advance_width;
            used <= limit
        })
        .collect()
}
