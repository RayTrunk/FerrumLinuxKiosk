//! The on-screen keyboard: which keys there are, where they are and what they look like. No I/O.
use crate::config::OskLayout;
use crate::status::Lang;
use fontdue::{Font, FontSettings};
use std::sync::LazyLock;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Text,
    Email,
    Url,
    Number,
    Phone,
}

/// What the last key does.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    Next,
    Ok,
    Open,
    Search,
    Newline,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Field {
    pub kind: Kind,
    pub action: Action,
    pub layout: OskLayout,
    pub lang: Lang,
    /// Size of the screen.
    pub screen: (u32, u32),
    /// The field is in the lower half, so the keyboard appears in the upper one.
    pub above: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Show(Field),
    Hide,
}

/// What the browser has to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Key {
    Text(String),
    Backspace,
    Action,
    Hide,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Press {
    Key(Key),
    Shift,
    Symbols,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Shift {
    #[default]
    Off,
    /// For one letter.
    Once,
    Locked,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Style {
    Letter,
    Function,
    Main,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Cap {
    pub press: Press,
    pub label: String,
    style: Style,
    /// The key is switched on, such as "Shift".
    on: bool,
    grow: f32,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

pub struct Board {
    pub field: Field,
    pub shift: Shift,
    pub symbols: bool,
    pub width: u32,
    pub height: u32,
    pub caps: Vec<Cap>,
    unit: f32,
}

struct Measures {
    unit: f32,
    pad: (f32, f32, f32),
    gap: f32,
    row: f32,
    tall: bool,
}

fn measures((width, height): (u32, u32)) -> Measures {
    let tall = height > width;
    let base = if tall { (1080.0, 1920.0) } else { (1920.0, 1080.0) };
    // Fingers do not shrink with the screen.
    let unit = (width as f32 / base.0).min(height as f32 / base.1).max(0.55);
    let pad = if tall { (14.0, 14.0, 14.0) } else { (18.0, 24.0, 24.0) };
    Measures {
        unit,
        pad: (pad.0 * unit, pad.1 * unit, pad.2 * unit),
        gap: if tall { 8.0 } else { 10.0 } * unit,
        row: 86.0 * unit,
        tall,
    }
}

fn cap(press: Press, label: &str, style: Style, grow: f32) -> Cap {
    Cap {
        press,
        label: label.into(),
        style,
        on: false,
        grow,
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    }
}

fn text(label: &str) -> Cap {
    cap(Press::Key(Key::Text(label.into())), label, Style::Letter, 1.0)
}

fn letters(row: &str) -> Vec<Cap> {
    row.chars().map(|c| text(&c.to_string())).collect()
}

impl Board {
    /// `width` is the one the compositor grants.
    pub fn new(field: Field, shift: Shift, symbols: bool, width: u32) -> Self {
        let mut board = Board {
            field,
            shift,
            symbols,
            width,
            height: Self::height(&field),
            caps: vec![],
            unit: measures(field.screen).unit,
        };
        board.arrange();
        board
    }

    fn numeric(field: &Field) -> bool {
        matches!(field.kind, Kind::Number | Kind::Phone)
    }

    pub fn height(field: &Field) -> u32 {
        let m = measures(field.screen);
        let rows = if Self::numeric(field) { 4.0 } else { 5.0 };
        (m.pad.0 + m.pad.2 + rows * m.row + (rows - 1.0) * m.gap).ceil() as u32
    }

    fn word(&self, german: &'static str, english: &'static str) -> &'static str {
        match self.field.lang {
            Lang::De => german,
            Lang::En => english,
        }
    }

    fn rows(&self) -> Vec<Vec<Cap>> {
        let function = |key: Key, label: &str, grow| cap(Press::Key(key), label, Style::Function, grow);
        let action = match self.field.action {
            Action::Next => self.word("Weiter", "Next"),
            Action::Ok => "OK",
            Action::Open => self.word("Öffnen", "Open"),
            Action::Search => self.word("Suchen", "Search"),
            Action::Newline => self.word("Neue Zeile", "New line"),
        };
        let action = |grow| cap(Press::Key(Key::Action), action, Style::Main, grow);
        let delete = self.word("Löschen", "Delete");
        let hide = self.word("Ausblenden", "Hide");
        if Self::numeric(&self.field) {
            let signs = if self.field.kind == Kind::Phone {
                ["+", "*", "#"]
            } else {
                ["-", ",", "."]
            };
            let row = |digits: &str, last: Cap| letters(digits).into_iter().chain([last]).collect::<Vec<_>>();
            return vec![
                row("123", function(Key::Backspace, delete, 1.0)),
                row("456", function(Key::Hide, hide, 1.0)),
                row("789", text(signs[0])),
                vec![text(signs[1]), text("0"), text(signs[2]), action(1.0)],
            ];
        }
        let block: [&str; 4] = match (self.symbols, self.field.layout) {
            (true, _) => ["1234567890", "@#€%&/()=?", "-_+*:;,.!\"", "'<>[]{}\\|~"],
            (false, OskLayout::De) => ["1234567890", "qwertzuiopü", "asdfghjklöä", "yxcvbnmß"],
            (false, OskLayout::En) => ["1234567890", "qwertyuiop", "asdfghjkl", "zxcvbnm"],
        };
        let mut rows: Vec<Vec<Cap>> = block.iter().map(|row| letters(row)).collect();
        if !self.symbols {
            let mut shift = cap(Press::Shift, self.word("Groß", "Shift"), Style::Function, 1.5);
            shift.on = self.shift != Shift::Off;
            if self.shift == Shift::Locked {
                shift.label = self.word("Fest", "Locked").into();
            }
            rows[3].insert(0, shift);
        }
        rows[3].push(function(Key::Backspace, delete, 1.5));
        let space = cap(Press::Key(Key::Text(" ".into())), "", Style::Letter, 6.0);
        let mut last = vec![cap(Press::Symbols, if self.symbols { "ABC" } else { "?#€" }, Style::Function, 1.5)];
        last.extend(match self.field.kind {
            Kind::Url => vec![
                text("/"),
                text("."),
                text("-"),
                text(if self.field.layout == OskLayout::De { ".de" } else { ".com" }),
                space,
            ],
            Kind::Email => vec![text("@"), text("."), text("-"), text("_"), space],
            _ => vec![text(","), space, text(".")],
        });
        last.push(function(Key::Hide, hide, 2.0));
        last.push(action(2.2));
        rows.push(last);
        if self.shift != Shift::Off && !self.symbols {
            for cap in rows[1..4].iter_mut().flatten() {
                if let Press::Key(Key::Text(text)) = &mut cap.press {
                    if text != "ß" {
                        *text = text.to_uppercase();
                        cap.label = text.clone();
                    }
                }
            }
        }
        rows
    }

    fn arrange(&mut self) {
        let m = measures(self.field.screen);
        let mut free = self.width as f32 - 2.0 * m.pad.1;
        let mut left = m.pad.1;
        if Self::numeric(&self.field) {
            let width = free.min(1120.0 * m.unit);
            left += (free - width) / 2.0;
            free = width;
        }
        let mut y = m.pad.0;
        self.caps = Vec::new();
        for row in self.rows() {
            let total: f32 = row.iter().map(|c| c.grow).sum();
            let share = (free - m.gap * (row.len() - 1) as f32) / total;
            let mut x = left;
            for mut cap in row {
                (cap.x, cap.y, cap.width, cap.height) = (x, y, share * cap.grow, m.row);
                x += cap.width + m.gap;
                self.caps.push(cap);
            }
            y += m.row + m.gap;
        }
    }

    /// The nearest key. Gaps belong to their neighbors, so that a touch is never lost.
    pub fn at(&self, x: f32, y: f32) -> Option<usize> {
        let gap = measures(self.field.screen).gap / 2.0 + 0.5;
        self.caps
            .iter()
            .position(|c| x >= c.x - gap && x < c.x + c.width + gap && y >= c.y - gap && y < c.y + c.height + gap)
    }

    /// Changes the board after a key was released and returns what the browser has to do.
    pub fn release(&mut self, index: usize) -> Option<Key> {
        let press = self.caps.get(index)?.press.clone();
        let key = match press {
            Press::Shift => {
                self.shift = match self.shift {
                    Shift::Off => Shift::Once,
                    Shift::Once => Shift::Locked,
                    Shift::Locked => Shift::Off,
                };
                None
            }
            Press::Symbols => {
                self.symbols = !self.symbols;
                None
            }
            Press::Key(key) => {
                if self.shift == Shift::Once && matches!(key, Key::Text(_)) {
                    self.shift = Shift::Off;
                }
                Some(key)
            }
        };
        self.arrange();
        key
    }

    /// Draws opaque pixels, 0xAARRGGBB. `pressed` are indexes of `caps`.
    pub fn draw(&self, pressed: &[usize]) -> Vec<u32> {
        const BOARD: u32 = 0xFF05070A;
        const EDGE: u32 = 0xFF5F7086;
        const LETTER: u32 = 0xFF202A36;
        const FUNCTION: u32 = 0xFF151C25;
        const BRIGHT: u32 = 0xFFF8FAFC;
        const GROUND: u32 = 0xFF0B0F14;
        const SPARK: u32 = 0xFF38BDF8;
        const ON_SPARK: u32 = 0xFF06121B;
        let mut canvas = Canvas {
            width: self.width as usize,
            pixels: vec![BOARD; (self.width * self.height) as usize],
        };
        let edge = (2.0 * self.unit).max(1.0);
        let top = if self.field.above { self.height as f32 - edge } else { 0.0 };
        canvas.fill(0.0, top, self.width as f32, edge, EDGE);
        let tall = measures(self.field.screen).tall;
        for (i, cap) in self.caps.iter().enumerate() {
            let (back, front) = match (pressed.contains(&i), cap.style, cap.on) {
                (true, Style::Main, _) => (0xFFBAE6FD, ON_SPARK),
                (true, ..) | (_, Style::Main, _) => (SPARK, ON_SPARK),
                (_, _, true) => (BRIGHT, GROUND),
                (_, Style::Function, _) => (FUNCTION, BRIGHT),
                (_, Style::Letter, _) => (LETTER, BRIGHT),
            };
            canvas.fill(cap.x, cap.y, cap.width, cap.height, back);
            let long = cap.label.chars().count() > 1;
            let size = match (long, tall) {
                (false, false) => 34.0,
                (false, true) => 30.0,
                (true, false) => 24.0,
                (true, true) => 20.0,
            };
            let font = if cap.style == Style::Main { &BOLD } else { &REGULAR };
            canvas.text(cap, font, size * self.unit, front);
        }
        canvas.pixels
    }
}

fn font(data: &[u8]) -> Font {
    Font::from_bytes(data, FontSettings::default()).expect("the built-in font is valid")
}
static REGULAR: LazyLock<Font> = LazyLock::new(|| font(include_bytes!("../assets/B612-Regular.otf")));
static BOLD: LazyLock<Font> = LazyLock::new(|| font(include_bytes!("../assets/B612-Bold.otf")));

struct Canvas {
    width: usize,
    pixels: Vec<u32>,
}

impl Canvas {
    fn fill(&mut self, x: f32, y: f32, width: f32, height: f32, color: u32) {
        let (left, right) = (x.round() as usize, ((x + width).round() as usize).min(self.width));
        for row in self
            .pixels
            .chunks_mut(self.width)
            .skip(y.round() as usize)
            .take(height.round() as usize)
        {
            row[left..right].fill(color);
        }
    }

    /// Centers the label, shrinking it if the key is too narrow.
    fn text(&mut self, cap: &Cap, font: &Font, size: f32, color: u32) {
        let width = |size: f32| cap.label.chars().map(|c| font.metrics(c, size).advance_width).sum::<f32>();
        let size = size * (cap.width * 0.9 / width(size).max(1.0)).min(1.0);
        let mut x = cap.x + (cap.width - width(size)) / 2.0;
        // Centered on capital letters, so that letters with and without tails share a line.
        let baseline = (cap.y + (cap.height + font.metrics('H', size).height as f32) / 2.0).round() as i32;
        for c in cap.label.chars() {
            let (m, bitmap) = font.rasterize(c, size);
            let (left, top) = (x.round() as i32 + m.xmin, baseline - m.ymin - m.height as i32);
            for (i, coverage) in bitmap.iter().enumerate().filter(|(_, c)| **c > 0) {
                let (px, py) = (left + (i % m.width) as i32, top + (i / m.width) as i32);
                if px >= 0 && py >= 0 && (px as usize) < self.width {
                    if let Some(pixel) = self.pixels.get_mut(py as usize * self.width + px as usize) {
                        *pixel = blend(*pixel, color, *coverage);
                    }
                }
            }
            x += m.advance_width;
        }
    }
}

fn blend(back: u32, front: u32, coverage: u8) -> u32 {
    let mix = |shift: u32| {
        let (b, f, c) = (back >> shift & 255, front >> shift & 255, u32::from(coverage));
        ((b * (255 - c) + f * c) / 255) << shift
    };
    0xFF00_0000 | mix(16) | mix(8) | mix(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(kind: Kind, screen: (u32, u32)) -> Field {
        Field {
            kind,
            action: Action::Next,
            layout: OskLayout::De,
            lang: Lang::De,
            screen,
            above: false,
        }
    }
    fn board(kind: Kind, screen: (u32, u32)) -> Board {
        Board::new(field(kind, screen), Shift::Off, false, screen.0)
    }
    fn tap(board: &mut Board, label: &str) -> Option<Key> {
        let cap = board.caps.iter().find(|c| c.label == label);
        let cap = cap.unwrap_or_else(|| panic!("no key {label}"));
        let index = board.at(cap.x + cap.width / 2.0, cap.y + cap.height / 2.0).unwrap();
        board.release(index)
    }
    fn text(label: &str) -> Option<Key> {
        Some(Key::Text(label.into()))
    }

    #[test]
    fn german_has_umlauts_and_capitals() {
        let mut b = board(Kind::Text, (1920, 1080));
        assert_eq!(tap(&mut b, "ü"), text("ü"));
        assert_eq!(tap(&mut b, "Groß"), None);
        assert_eq!(tap(&mut b, "Ä"), text("Ä"));
        assert_eq!(tap(&mut b, "ä"), text("ä"), "one capital only");
        tap(&mut b, "Groß");
        tap(&mut b, "Groß");
        assert_eq!(tap(&mut b, "Ö"), text("Ö"));
        assert_eq!(tap(&mut b, "ß"), text("ß"));
        assert_eq!(tap(&mut b, "Z"), text("Z"), "locked");
        tap(&mut b, "Fest");
        assert_eq!(tap(&mut b, "z"), text("z"));
        tap(&mut b, "?#€");
        assert_eq!(tap(&mut b, "€"), text("€"));
        assert_eq!(tap(&mut b, "Löschen"), Some(Key::Backspace));
        assert_eq!(tap(&mut b, "Weiter"), Some(Key::Action));
    }

    #[test]
    fn every_kind_of_field_has_the_keys_it_needs() {
        for (kind, keys) in [
            (Kind::Text, vec!["a", "0", ",", "."]),
            (Kind::Url, vec!["/", ".", ".de", "a"]),
            (Kind::Email, vec!["@", ".", "_", "a"]),
            (Kind::Number, vec!["0", "9", ",", "-"]),
            (Kind::Phone, vec!["0", "9", "+"]),
        ] {
            let b = board(kind, (1920, 1080));
            for key in keys {
                assert!(b.caps.iter().any(|c| c.label == key), "{kind:?} has no {key}");
            }
            for key in [Key::Backspace, Key::Hide, Key::Action] {
                assert!(b.caps.iter().any(|c| c.press == Press::Key(key.clone())), "{kind:?} {key:?}");
            }
        }
    }

    #[test]
    fn keys_fill_the_width_without_overlapping() {
        for screen in [(1920, 1080), (1080, 1920), (1024, 768), (800, 600), (3840, 2160)] {
            for kind in [Kind::Text, Kind::Url, Kind::Number] {
                let b = board(kind, screen);
                assert!(b.height < screen.1 * 3 / 5, "{screen:?} {}", b.height);
                for (i, c) in b.caps.iter().enumerate() {
                    assert!(c.x >= 0.0 && c.x + c.width <= screen.0 as f32 + 0.5 && c.y + c.height <= b.height as f32);
                    assert!(c.height >= 44.0, "{screen:?}");
                    assert_eq!(b.at(c.x + 1.0, c.y + 1.0), Some(i));
                }
            }
        }
        let b = board(Kind::Text, (1920, 1080));
        assert!(
            (0..1920).all(|x| !(24..=1890).contains(&x) || b.at(x as f32, 60.0).is_some()),
            "gaps belong to a key"
        );
    }

    #[test]
    fn draws_keys_and_labels() {
        let b = board(Kind::Text, (1920, 1080));
        let pixels = b.draw(&[]);
        assert_eq!(pixels.len(), (b.width * b.height) as usize);
        let bright = |b: &Board, pixels: &[u32], label: &str| {
            let c = b.caps.iter().find(|c| c.label == label).unwrap();
            let rows = c.y as usize..(c.y + c.height) as usize;
            let bright = |y: usize| {
                (c.x as usize..(c.x + c.width) as usize)
                    .filter(|x| pixels[y * b.width as usize + x] == 0xFFF8FAFC)
                    .count()
            };
            rows.map(bright).sum::<usize>()
        };
        for label in ["q", "ü", "ß", "8", "Löschen"] {
            assert!(bright(&b, &pixels, label) > 20, "{label} is not visible");
        }
        let a = b.caps.iter().position(|c| c.label == "a").unwrap();
        assert_ne!(b.draw(&[a]), pixels);
    }
}
