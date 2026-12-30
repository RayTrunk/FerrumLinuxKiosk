//! The framebuffer and the keyboard of the installer.
use super::view::View;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::time::Duration;

/// Not used by the Debian installer
const TERMINAL: &str = "/dev/tty8";
const NUMBER: libc::c_ulong = 8;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Key {
    Back,
    Next,
    Enter,
}

pub struct Console {
    terminal: Option<File>,
    graphics: bool,
}

/// How the pixels are arranged in /dev/fb0.
#[derive(Debug, Clone, Copy)]
struct Layout {
    width: usize,
    height: usize,
    /// Bytes per line and per pixel
    stride: usize,
    bytes: usize,
    /// Offset and length of red, green and blue
    colors: [(u32, u32); 3],
}

impl Layout {
    fn read(screen: &File) -> Option<Self> {
        const VARIABLE: libc::c_ulong = 0x4600;
        const FIXED: libc::c_ulong = 0x4602;
        let (mut variable, mut fixed) = ([0u32; 40], [0u32; 20]);
        // The kernel fills 160 and 80 bytes.
        let answers = unsafe {
            [
                libc::ioctl(screen.as_raw_fd(), VARIABLE as _, variable.as_mut_ptr()),
                libc::ioctl(screen.as_raw_fd(), FIXED as _, fixed.as_mut_ptr()),
            ]
        };
        let layout = Self {
            width: variable[0] as usize,
            height: variable[1] as usize,
            stride: fixed[12] as usize,
            bytes: variable[6] as usize / 8,
            colors: [8, 11, 14].map(|at| (variable[at], variable[at + 1])),
        };
        let usable = answers == [0, 0]
            && (2..=4).contains(&layout.bytes)
            && layout.width >= 320
            && layout.height >= 200
            && layout.stride >= layout.width * layout.bytes
            && layout.colors.iter().all(|(at, bits)| (1..=8).contains(bits) && at + bits <= 32);
        usable.then_some(layout)
    }

    fn convert(&self, pixels: &[u32]) -> Vec<u8> {
        let mut out = vec![0; self.stride * self.height];
        for (row, line) in pixels.chunks(self.width).zip(out.chunks_mut(self.stride)) {
            for (pixel, place) in row.iter().zip(line.chunks_mut(self.bytes)) {
                let mut value = 0;
                for (shift, (at, bits)) in [16, 8, 0].into_iter().zip(self.colors) {
                    value |= ((pixel >> shift & 255) >> (8 - bits)) << at;
                }
                place.copy_from_slice(&value.to_le_bytes()[..self.bytes]);
            }
        }
        out
    }
}

fn framebuffer() -> Option<(File, Layout)> {
    let screen = OpenOptions::new().read(true).write(true).open("/dev/fb0").ok()?;
    let layout = Layout::read(&screen)?;
    Some((screen, layout))
}

impl Console {
    /// Brings its own terminal to the front. In graphics mode the kernel writes nothing over it and
    /// no key leads to another one.
    pub fn open() -> Self {
        const ACTIVATE: libc::c_ulong = 0x5606;
        const WAIT_ACTIVE: libc::c_ulong = 0x5607;
        const SET_MODE: libc::c_ulong = 0x4B3A;
        const GRAPHICS: libc::c_ulong = 1;
        let graphics = framebuffer().is_some();
        let terminal = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
            .open(TERMINAL)
            .ok();
        if let Some(terminal) = &terminal {
            let fd = terminal.as_raw_fd();
            unsafe {
                let mut mode: libc::termios = std::mem::zeroed();
                libc::tcgetattr(fd, &mut mode);
                libc::cfmakeraw(&mut mode);
                libc::tcsetattr(fd, libc::TCSANOW, &mode);
                libc::ioctl(fd, ACTIVATE as _, NUMBER);
                libc::ioctl(fd, WAIT_ACTIVE as _, NUMBER);
                if graphics {
                    libc::ioctl(fd, SET_MODE as _, GRAPHICS);
                }
                // Keys from the time before the first picture were meant for something else.
                libc::tcflush(fd, libc::TCIFLUSH);
            }
        }
        Self { terminal, graphics }
    }

    pub fn draw(&mut self, view: &View) {
        if self.graphics {
            if let Some((screen, layout)) = framebuffer() {
                let (pixels, _) = view.render(layout.width, layout.height);
                let _ = screen.write_all_at(&layout.convert(&pixels), 0);
                return;
            }
        }
        if let Some(terminal) = &mut self.terminal {
            let _ = write!(terminal, "\x1b[2J\x1b[H{}", view.text());
        }
    }

    pub fn key(&mut self, patience: Duration) -> Option<Key> {
        let Some(terminal) = &mut self.terminal else {
            std::thread::sleep(patience);
            return None;
        };
        let mut wait = libc::pollfd {
            fd: terminal.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&mut wait, 1, patience.as_millis() as i32) } <= 0 {
            return None;
        }
        let mut bytes = [0; 16];
        match terminal.read(&mut bytes) {
            Ok(count) if count > 0 => key(&bytes[..count]),
            _ => {
                std::thread::sleep(patience);
                None
            }
        }
    }
}

fn key(bytes: &[u8]) -> Option<Key> {
    match bytes {
        [b'\r' | b'\n', ..] => Some(Key::Enter),
        b"\x1b[D" | b"\x1b[A" | b"\x1b[Z" => Some(Key::Back),
        b"\x1b[C" | b"\x1b[B" | b"\t" => Some(Key::Next),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_fit_every_arrangement_of_pixels() {
        let layout = |bytes, colors| Layout {
            width: 2,
            height: 1,
            stride: 2 * bytes + 1,
            bytes,
            colors,
        };
        let pixels = [0xFF38_BDF8, 0xFFFF_FFFF];
        let usual = layout(4, [(16, 8), (8, 8), (0, 8)]).convert(&pixels);
        assert_eq!(usual, [0xF8, 0xBD, 0x38, 0, 0xFF, 0xFF, 0xFF, 0, 0]);
        let small = layout(2, [(11, 5), (5, 6), (0, 5)]).convert(&pixels);
        assert_eq!(small, [0xFF, 0x3D, 0xFF, 0xFF, 0]);
        let swapped = layout(3, [(0, 8), (8, 8), (16, 8)]).convert(&pixels);
        assert_eq!(swapped, [0x38, 0xBD, 0xF8, 0xFF, 0xFF, 0xFF, 0]);
    }

    #[test]
    fn knows_the_keys() {
        assert_eq!(key(b"\r"), Some(Key::Enter));
        assert_eq!(key(b"\x1b[C"), Some(Key::Next));
        assert_eq!(key(b"\x1b[D"), Some(Key::Back));
        assert_eq!(key(b"y"), None);
        assert_eq!(key(b"\x1b"), None);
    }
}
