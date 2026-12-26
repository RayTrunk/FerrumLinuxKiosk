//! Takes a picture of what the display really shows, including the on-screen keyboard.
use anyhow::{bail, ensure, Context, Result};
use jpeg_encoder::{ColorType, Encoder};
use std::io::Read;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_buffer, wl_output, wl_registry, wl_shm, wl_shm_pool};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, QueueHandle, WEnum};
use wayland_protocols_wlr::screencopy::v1::client::zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1};
use wayland_protocols_wlr::screencopy::v1::client::zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1;

const MAX_WIDTH: usize = 960;
const MAX_BYTES: usize = 512 * 1024;
/// A display that is switched off never delivers a frame.
const PATIENCE: Duration = Duration::from_secs(3);

/// Pixels of 4 bytes as the compositor delivers them, in the orientation of the panel.
struct Frame {
    bytes: Vec<u8>,
    width: usize,
    height: usize,
    stride: usize,
    /// Red comes first, otherwise blue.
    red_first: bool,
    /// The first line is the lowest one.
    flipped: bool,
    /// How far the picture is turned, clockwise as in the settings.
    rotation: u16,
}

impl Frame {
    /// The size of the picture as somebody in front of the display sees it.
    fn size(&self) -> (usize, usize) {
        match self.rotation {
            90 | 270 => (self.height, self.width),
            _ => (self.width, self.height),
        }
    }

    fn pixel(&self, x: usize, y: usize) -> [u8; 3] {
        let (right, bottom) = (self.width - 1, self.height - 1);
        let (px, py) = match self.rotation {
            90 => (right - y, x),
            180 => (right - x, bottom - y),
            270 => (y, bottom - x),
            _ => (x, y),
        };
        let py = if self.flipped { bottom - py } else { py };
        let at = py * self.stride + px * 4;
        let [a, b, c] = [self.bytes[at], self.bytes[at + 1], self.bytes[at + 2]];
        if self.red_first {
            [a, b, c]
        } else {
            [c, b, a]
        }
    }

    /// Averages the pixels, so that small text stays readable.
    fn shrink(&self, max_width: usize) -> (Vec<u8>, usize, usize) {
        let (width, height) = self.size();
        let new_width = width.min(max_width);
        let new_height = (height * new_width / width).max(1);
        let span = |i: usize, new: usize, old: usize| i * old / new..((i + 1) * old / new).max(i * old / new + 1);
        let mut rgb = Vec::with_capacity(new_width * new_height * 3);
        for y in 0..new_height {
            for x in 0..new_width {
                let (mut sum, mut count) = ([0u32; 3], 0);
                for sy in span(y, new_height, height) {
                    for sx in span(x, new_width, width) {
                        for (sum, value) in sum.iter_mut().zip(self.pixel(sx, sy)) {
                            *sum += u32::from(value);
                        }
                        count += 1;
                    }
                }
                rgb.extend(sum.map(|s| (s / count) as u8));
            }
        }
        (rgb, new_width, new_height)
    }
}

fn jpeg(rgb: &[u8], width: usize, height: usize) -> Result<Vec<u8>> {
    for quality in [80, 60, 35, 15] {
        let mut picture = Vec::new();
        Encoder::new(&mut picture, quality).encode(rgb, width as u16, height as u16, ColorType::Rgb)?;
        if picture.len() <= MAX_BYTES {
            return Ok(picture);
        }
    }
    bail!("the picture is too large")
}

struct State {
    shm: wl_shm::WlShm,
    rotation: u16,
    memory: Option<std::fs::File>,
    frame: Option<Frame>,
    result: Option<Result<(), &'static str>>,
}

/// Blocks for up to 3 seconds. Returns a JPEG.
pub fn capture() -> Result<Vec<u8>> {
    let connection = Connection::connect_to_env()?;
    let (globals, mut queue): (_, EventQueue<State>) = registry_queue_init(&connection)?;
    let handle = queue.handle();
    let manager: ZwlrScreencopyManagerV1 = globals.bind(&handle, 1..=1, ())?;
    let output: wl_output::WlOutput = globals.bind(&handle, 1..=3, ()).context("no display is connected")?;
    let mut state = State {
        shm: globals.bind(&handle, 1..=1, ())?,
        rotation: 0,
        memory: None,
        frame: None,
        result: None,
    };
    queue.roundtrip(&mut state)?;
    manager.capture_output(0, &output, &handle, ());
    let end = Instant::now() + PATIENCE;
    while state.result.is_none() {
        queue.flush()?;
        let Some(reading) = queue.prepare_read() else {
            queue.dispatch_pending(&mut state)?;
            continue;
        };
        let left = end.saturating_duration_since(Instant::now());
        ensure!(!left.is_zero(), "the display is switched off");
        let mut fd = libc::pollfd {
            fd: reading.connection_fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&mut fd, 1, left.as_millis() as i32 + 1) } > 0 {
            reading.read()?;
        } else {
            drop(reading);
        }
        queue.dispatch_pending(&mut state)?;
    }
    if let Some(Err(why)) = state.result {
        bail!(why);
    }
    let (mut frame, mut memory) = state.frame.zip(state.memory).context("no picture")?;
    // The compositor has written through its own mapping, this handle still stands at the start.
    memory.read_to_end(&mut frame.bytes)?;
    ensure!(frame.bytes.len() >= frame.stride * frame.height, "the picture is incomplete");
    frame.rotation = state.rotation;
    let (rgb, width, height) = frame.shrink(MAX_WIDTH);
    jpeg(&rgb, width, height)
}

impl Dispatch<ZwlrScreencopyFrameV1, ()> for State {
    fn event(
        state: &mut Self,
        frame: &ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        _: &(),
        _: &Connection,
        handle: &QueueHandle<Self>,
    ) {
        use wl_shm::Format::{Abgr8888, Argb8888, Xbgr8888, Xrgb8888};
        match event {
            zwlr_screencopy_frame_v1::Event::Buffer {
                format: WEnum::Value(format @ (Abgr8888 | Argb8888 | Xbgr8888 | Xrgb8888)),
                width,
                height,
                stride,
            } => {
                let size = i64::from(stride) * i64::from(height);
                let fd = unsafe { libc::memfd_create(c"flk-screenshot".as_ptr(), libc::MFD_CLOEXEC) };
                if fd < 0 || unsafe { libc::ftruncate(fd, size) } != 0 {
                    state.result = Some(Err("not enough memory"));
                    return;
                }
                let memory = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
                let pool = state.shm.create_pool(memory.as_fd(), size as i32, handle, ());
                let buffer = pool.create_buffer(0, width as i32, height as i32, stride as i32, format, handle, ());
                frame.copy(&buffer);
                state.memory = Some(memory);
                state.frame = Some(Frame {
                    bytes: Vec::new(),
                    width: width as usize,
                    height: height as usize,
                    stride: stride as usize,
                    red_first: matches!(format, Abgr8888 | Xbgr8888),
                    flipped: false,
                    rotation: 0,
                });
            }
            zwlr_screencopy_frame_v1::Event::Buffer { .. } => state.result = Some(Err("unknown picture format")),
            zwlr_screencopy_frame_v1::Event::Flags {
                flags: WEnum::Value(flags),
            } => {
                if let Some(frame) = &mut state.frame {
                    frame.flipped = flags.contains(zwlr_screencopy_frame_v1::Flags::YInvert);
                }
            }
            zwlr_screencopy_frame_v1::Event::Ready { .. } => state.result = Some(Ok(())),
            zwlr_screencopy_frame_v1::Event::Failed => state.result = Some(Err("the display is switched off")),
            _ => {}
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for State {
    fn event(state: &mut Self, _: &wl_output::WlOutput, event: wl_output::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_output::Event::Geometry {
            transform: WEnum::Value(transform),
            ..
        } = event
        {
            state.rotation = match transform {
                // Wayland counts the other way round than sway and the settings of flk.
                wl_output::Transform::_90 => 270,
                wl_output::Transform::_180 => 180,
                wl_output::Transform::_270 => 90,
                _ => 0,
            };
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(State: ZwlrScreencopyManagerV1);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_buffer::WlBuffer);

#[cfg(test)]
mod tests {
    use super::*;

    /// A panel of 4 x 2 pixels whose blue value counts up from the top left.
    fn frame(rotation: u16) -> Frame {
        let bytes = (0..2u8).flat_map(|y| (0..4u8).flat_map(move |x| [y * 4 + x, 100, 200, 0]).chain([9, 9, 9, 9]));
        Frame {
            bytes: bytes.collect(),
            width: 4,
            height: 2,
            stride: 20,
            red_first: false,
            flipped: false,
            rotation,
        }
    }
    fn corner(frame: &Frame) -> u8 {
        frame.pixel(0, 0)[2]
    }

    #[test]
    fn the_picture_is_upright_with_every_rotation() {
        // The same corners of the panel as in touch.rs.
        for (rotation, size, first) in [(0, (4, 2), 0), (90, (2, 4), 3), (180, (4, 2), 7), (270, (2, 4), 4)] {
            let f = frame(rotation);
            assert_eq!((f.size(), corner(&f)), (size, first), "{rotation}");
        }
        assert_eq!(frame(0).pixel(1, 0), [200, 100, 1]);
        let mut f = frame(0);
        f.flipped = true;
        assert_eq!(corner(&f), 4);
        f.red_first = true;
        assert_eq!(f.pixel(0, 0), [4, 100, 200]);
    }

    #[test]
    fn shrinking_averages_and_never_enlarges() {
        let (rgb, width, height) = frame(0).shrink(2);
        assert_eq!((width, height, rgb.len()), (2, 1, 6));
        assert_eq!(rgb[..3], [200, 100, 2], "0, 1, 4 and 5");
        let (_, width, height) = frame(0).shrink(960);
        assert_eq!((width, height), (4, 2));
    }

    #[test]
    fn a_noisy_picture_stays_within_the_limit() {
        let mut seed = 1u32;
        let noise: Vec<u8> = (0..960 * 1706 * 3)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 24) as u8
            })
            .collect();
        let picture = jpeg(&noise, 960, 1706).unwrap();
        assert!(
            picture.len() <= MAX_BYTES && picture.starts_with(&[0xff, 0xd8, 0xff]),
            "{}",
            picture.len()
        );
    }
}
