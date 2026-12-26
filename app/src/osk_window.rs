//! Shows the on-screen keyboard on a layer above the browser. It never takes the keyboard focus,
//! and pages cannot see, cover or block it.
use crate::osk::{Board, Command, Key, Press, Shift};
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_buffer, wl_compositor, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface, wl_touch};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, QueueHandle, WEnum};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1};

const REPEAT_DELAY: Duration = Duration::from_millis(450);
const REPEAT: Duration = Duration::from_millis(60);
const LEFT_BUTTON: u32 = 0x110;
/// The mouse counts as one more finger.
const MOUSE: i32 = -1;

#[derive(Clone)]
pub struct Handle {
    commands: Sender<Command>,
    wake: Arc<OwnedFd>,
}

impl Handle {
    pub fn send(&self, command: Command) {
        if self.commands.send(command).is_ok() {
            unsafe { libc::eventfd_write(self.wake.as_raw_fd(), 1) };
        }
    }
}

/// Runs in a thread of its own until the compositor ends.
pub fn start(keys: impl Fn(Key) + Send + 'static) -> Result<Handle> {
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let wake = Arc::new(unsafe { OwnedFd::from_raw_fd(fd) });
    let (commands, queue) = channel();
    let handle = Handle {
        commands,
        wake: wake.clone(),
    };
    std::thread::Builder::new().name("keyboard".into()).spawn(move || {
        if let Err(error) = run(queue, &wake, keys) {
            eprintln!("[flk] On-screen keyboard: {error:#}");
        }
    })?;
    Ok(handle)
}

struct Window {
    surface: wl_surface::WlSurface,
    layer: ZwlrLayerSurfaceV1,
}

struct State {
    compositor: wl_compositor::WlCompositor,
    shm: wl_shm::WlShm,
    layers: ZwlrLayerShellV1,
    window: Option<Window>,
    board: Option<Board>,
    /// The compositor has granted the size.
    ready: bool,
    /// Finger and the key it is on.
    fingers: HashMap<i32, usize>,
    mouse: (f32, f32),
    repeat: Option<(i32, Instant)>,
    keys: Box<dyn Fn(Key)>,
}

fn run(commands: Receiver<Command>, wake: &OwnedFd, keys: impl Fn(Key) + 'static) -> Result<()> {
    let connection = Connection::connect_to_env()?;
    let (globals, mut queue): (_, EventQueue<State>) = registry_queue_init(&connection)?;
    let handle = queue.handle();
    let _seat: wl_seat::WlSeat = globals.bind(&handle, 1..=5, ())?;
    let mut state = State {
        compositor: globals.bind(&handle, 1..=4, ())?,
        shm: globals.bind(&handle, 1..=1, ())?,
        layers: globals.bind(&handle, 1..=4, ()).context("the compositor has no layers")?,
        window: None,
        board: None,
        ready: false,
        fingers: HashMap::new(),
        mouse: (0.0, 0.0),
        repeat: None,
        keys: Box::new(keys),
    };
    loop {
        queue.dispatch_pending(&mut state)?;
        while let Ok(command) = commands.try_recv() {
            state.command(command, &handle);
        }
        state.repeat(&handle);
        queue.flush()?;
        let Some(reading) = queue.prepare_read() else { continue };
        let timeout = state
            .repeat
            .map_or(-1, |(_, at)| at.saturating_duration_since(Instant::now()).as_millis() as i32 + 1);
        let entry = |fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let mut fds = [entry(reading.connection_fd().as_raw_fd()), entry(wake.as_raw_fd())];
        unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) };
        if fds[1].revents != 0 {
            unsafe { libc::eventfd_read(wake.as_raw_fd(), &mut 0) };
        }
        if fds[0].revents != 0 {
            reading.read()?;
        }
    }
}

impl State {
    fn command(&mut self, command: Command, handle: &QueueHandle<Self>) {
        match command {
            Command::Hide => self.close(),
            Command::Show(field) => {
                let same = |b: &Board| {
                    (b.field.above, b.field.screen, Board::height(&b.field)) == (field.above, field.screen, Board::height(&field))
                };
                if self.window.is_some() && self.board.as_ref().is_some_and(same) {
                    let width = self.board.as_ref().map_or(0, |b| b.width);
                    self.board = Some(Board::new(field, Shift::Off, false, width));
                    self.fingers.clear();
                    return self.draw(handle);
                }
                self.close();
                self.board = Some(Board::new(field, Shift::Off, false, field.screen.0));
                let surface = self.compositor.create_surface(handle, ());
                let layer = self
                    .layers
                    .get_layer_surface(&surface, None, Layer::Overlay, "flk-keyboard".into(), handle, ());
                let edge = if field.above { Anchor::Top } else { Anchor::Bottom };
                layer.set_anchor(edge | Anchor::Left | Anchor::Right);
                layer.set_size(0, Board::height(&field));
                layer.set_exclusive_zone(-1);
                layer.set_keyboard_interactivity(KeyboardInteractivity::None);
                surface.commit();
                self.window = Some(Window { surface, layer });
            }
        }
    }

    fn close(&mut self) {
        if let Some(window) = self.window.take() {
            window.layer.destroy();
            window.surface.destroy();
        }
        (self.board, self.ready, self.repeat) = (None, false, None);
        self.fingers.clear();
    }

    fn draw(&mut self, handle: &QueueHandle<Self>) {
        let (Some(window), Some(board), true) = (&self.window, &self.board, self.ready) else {
            return;
        };
        let pressed: Vec<usize> = self.fingers.values().copied().collect();
        let bytes: Vec<u8> = board.draw(&pressed).into_iter().flat_map(u32::to_le_bytes).collect();
        let (width, height) = (board.width as i32, board.height as i32);
        let fd = unsafe { libc::memfd_create(c"flk-keyboard".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return;
        }
        let mut file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
        if file.write_all(&bytes).is_err() {
            return;
        }
        let pool = self.shm.create_pool(file.as_fd(), bytes.len() as i32, handle, ());
        let buffer = pool.create_buffer(0, width, height, width * 4, wl_shm::Format::Xrgb8888, handle, ());
        pool.destroy();
        window.surface.attach(Some(&buffer), 0, 0);
        window.surface.damage_buffer(0, 0, width, height);
        window.surface.commit();
    }

    fn down(&mut self, finger: i32, x: f32, y: f32, handle: &QueueHandle<Self>) {
        let Some((index, press)) = self.board.as_ref().and_then(|b| b.at(x, y).map(|i| (i, b.caps[i].press.clone()))) else {
            return;
        };
        self.fingers.insert(finger, index);
        if press == Press::Key(Key::Backspace) {
            (self.keys)(Key::Backspace);
            self.repeat = Some((finger, Instant::now() + REPEAT_DELAY));
        }
        self.draw(handle);
    }

    fn up(&mut self, finger: i32, handle: &QueueHandle<Self>) {
        let (Some(index), Some(board)) = (self.fingers.remove(&finger), &mut self.board) else {
            return;
        };
        if self.repeat.is_some_and(|(f, _)| f == finger) {
            self.repeat = None;
        }
        if let Some(key) = board.release(index).filter(|k| *k != Key::Backspace) {
            (self.keys)(key);
        }
        // Other fingers may now be on a different key, their old one no longer counts.
        let caps = board.caps.len();
        self.fingers.retain(|_, index| *index < caps);
        self.draw(handle);
    }

    fn repeat(&mut self, _handle: &QueueHandle<Self>) {
        if let Some((_, at)) = &mut self.repeat {
            if Instant::now() >= *at {
                *at = Instant::now() + REPEAT;
                (self.keys)(Key::Backspace);
            }
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for State {
    fn event(
        state: &mut Self,
        layer: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        handle: &QueueHandle<Self>,
    ) {
        if state.window.as_ref().is_none_or(|w| w.layer != *layer) {
            return;
        }
        match event {
            zwlr_layer_surface_v1::Event::Configure { serial, width, .. } => {
                layer.ack_configure(serial);
                if let Some(board) = state.board.take() {
                    let width = if width == 0 { board.width } else { width };
                    state.board = Some(Board::new(board.field, board.shift, board.symbols, width));
                }
                state.ready = true;
                state.draw(handle);
            }
            zwlr_layer_surface_v1::Event::Closed => state.close(),
            _ => {}
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(_: &mut Self, seat: &wl_seat::WlSeat, event: wl_seat::Event, _: &(), _: &Connection, handle: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(can),
        } = event
        {
            // Sent again when a device is plugged in. An object that is not needed any more does no harm.
            if can.contains(wl_seat::Capability::Touch) {
                seat.get_touch(handle, ());
            }
            if can.contains(wl_seat::Capability::Pointer) {
                seat.get_pointer(handle, ());
            }
        }
    }
}

impl Dispatch<wl_touch::WlTouch, ()> for State {
    fn event(state: &mut Self, _: &wl_touch::WlTouch, event: wl_touch::Event, _: &(), _: &Connection, handle: &QueueHandle<Self>) {
        match event {
            wl_touch::Event::Down { id, x, y, .. } => state.down(id, x as f32, y as f32, handle),
            wl_touch::Event::Up { id, .. } => state.up(id, handle),
            wl_touch::Event::Cancel => {
                state.fingers.clear();
                state.repeat = None;
                state.draw(handle);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for State {
    fn event(state: &mut Self, _: &wl_pointer::WlPointer, event: wl_pointer::Event, _: &(), _: &Connection, handle: &QueueHandle<Self>) {
        match event {
            wl_pointer::Event::Enter { surface_x, surface_y, .. } | wl_pointer::Event::Motion { surface_x, surface_y, .. } => {
                state.mouse = (surface_x as f32, surface_y as f32);
            }
            wl_pointer::Event::Button {
                button: LEFT_BUTTON,
                state: WEnum::Value(pressed),
                ..
            } => {
                let (x, y) = state.mouse;
                if pressed == wl_pointer::ButtonState::Pressed {
                    state.down(MOUSE, x, y, handle);
                } else {
                    state.up(MOUSE, handle);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for State {
    fn event(_: &mut Self, buffer: &wl_buffer::WlBuffer, event: wl_buffer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_buffer::Event::Release = event {
            buffer.destroy();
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

delegate_noop!(State: ignore wl_compositor::WlCompositor);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_surface::WlSurface);
delegate_noop!(State: ignore ZwlrLayerShellV1);
