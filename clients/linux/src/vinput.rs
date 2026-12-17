//! Drive-mode input for wlroots-style compositors (Hyprland, Sway) without a
//! RemoteDesktop portal: the wlr virtual pointer (`zwlr_virtual_pointer_v1`)
//! and the virtual keyboard (`zwp_virtual_keyboard_v1`). Both post real,
//! system-wide input, exactly as a person at the machine would.
//!
//! The keyboard carries its own keymap: every keysym the agent needs gets a
//! keycode of its own (as wtype does), so typing never depends on the user's
//! layout, and modifiers are mapped so the compositor tracks Shift, Control,
//! Alt and Super from the key events.
//!
//! Coordinates arrive as global points in the captured stream's space; the
//! pointer is bound to the one output being driven and moved with
//! `motion_absolute` scaled by that stream's size.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::io::Write;
use std::os::fd::AsFd;
use std::rc::Rc;
use std::time::Instant;

use freefall_client_core::backend::Input;
use freefall_client_core::lines::Button;
use freefall_client_core::plan::PlannedEvent;
use freefall_client_core::protocol::Mode;
use freefall_client_core::privacy::TargetBinding;
use wayland_client::protocol::{wl_output, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1, zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1, zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};

use crate::input::{self, Op};
use crate::keysyms;

/// Linux evdev codes for the pointer buttons.
fn button_code(b: Button) -> u32 {
    keysyms::evdev_button(b) as u32
}

const SHIFT: u32 = 1;
const CONTROL: u32 = 4;
const ALT: u32 = 8;
const SUPER: u32 = 64;

/// Modifier keysyms and the XKB modifier they set.
fn modifier_of(keysym: u32) -> Option<(u32, &'static str)> {
    match keysym {
        0xffe1 | 0xffe2 => Some((SHIFT, "Shift")),
        0xffe3 | 0xffe4 => Some((CONTROL, "Control")),
        0xffe9 | 0xffea => Some((ALT, "Mod1")),
        0xffeb | 0xffec => Some((SUPER, "Mod4")),
        _ => None,
    }
}

#[derive(Default)]
struct Globals {
    seat: Option<wl_seat::WlSeat>,
    outputs: Vec<(wl_output::WlOutput, Option<String>)>,
    pointer_manager: Option<ZwlrVirtualPointerManagerV1>,
    keyboard_manager: Option<ZwpVirtualKeyboardManagerV1>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Globals {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global { name, interface, version } = event {
            match interface.as_str() {
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind::<wl_seat::WlSeat, _, _>(name, version.min(7), qh, ()));
                }
                "wl_output" => {
                    let o = registry.bind::<wl_output::WlOutput, _, _>(name, version.min(4), qh, ());
                    state.outputs.push((o, None));
                }
                "zwlr_virtual_pointer_manager_v1" => {
                    state.pointer_manager = Some(registry.bind(name, version.min(2), qh, ()));
                }
                "zwp_virtual_keyboard_manager_v1" => {
                    state.keyboard_manager = Some(registry.bind(name, 1, qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for Globals {
    fn event(
        state: &mut Self,
        output: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event
            && let Some(slot) = state.outputs.iter_mut().find(|(o, _)| o == output)
        {
            slot.1 = Some(name);
        }
    }
}

macro_rules! ignore_events {
    ($($t:ty),*) => {$(
        impl Dispatch<$t, ()> for Globals {
            fn event(_: &mut Self, _: &$t, _: <$t as wayland_client::Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
    )*};
}
ignore_events!(
    wl_seat::WlSeat,
    ZwlrVirtualPointerManagerV1,
    ZwlrVirtualPointerV1,
    ZwpVirtualKeyboardManagerV1,
    ZwpVirtualKeyboardV1
);

/// The keymap: keysym -> keycode (evdev code; XKB keycode = code + 8).
struct Keymap {
    codes: BTreeMap<u32, u32>,
}

impl Keymap {
    fn new() -> Self {
        let mut k = Keymap { codes: BTreeMap::new() };
        // The modifiers first, so they keep their codes as the map grows.
        for sym in [0xffe1, 0xffe3, 0xffe9, 0xffeb] {
            k.add(sym);
        }
        k
    }

    fn add(&mut self, keysym: u32) -> bool {
        if self.codes.contains_key(&keysym) {
            return false;
        }
        // evdev 1.. (XKB 9..); 247 codes is far more than one session needs.
        let code = self.codes.len() as u32 + 1;
        self.codes.insert(keysym, code);
        true
    }

    fn text(&self) -> String {
        let mut keycodes = String::new();
        let mut symbols = String::new();
        let mut modmap = String::new();
        for (sym, code) in &self.codes {
            let xkb = code + 8;
            keycodes.push_str(&format!("    <K{xkb}> = {xkb};\n"));
            symbols.push_str(&format!("    key <K{xkb}> {{ [ 0x{sym:08x} ] }};\n"));
            if let Some((_, name)) = modifier_of(*sym) {
                modmap.push_str(&format!("    modifier_map {name} {{ <K{xkb}> }};\n"));
            }
        }
        format!(
            "xkb_keymap {{\n  xkb_keycodes \"freefall\" {{\n    minimum = 8;\n    maximum = 255;\n{keycodes}  }};\n  \
             xkb_types \"freefall\" {{ include \"complete\" }};\n  \
             xkb_compatibility \"freefall\" {{ include \"complete\" }};\n  \
             xkb_symbols \"freefall\" {{\n{symbols}{modmap}  }};\n}};\n"
        )
    }
}

pub struct VirtualInput {
    conn: Connection,
    queue: EventQueue<Globals>,
    state: Globals,
    pointer: ZwlrVirtualPointerV1,
    keyboard: ZwpVirtualKeyboardV1,
    keymap: Keymap,
    uploaded: usize,
    /// Stream bounds `[x, y, w, h]` in global points, from the capture.
    bounds: Rc<Cell<Option<[f64; 4]>>>,
    started: Instant,
    mods: u32,
    held_keys: Vec<u32>,
    held_buttons: Vec<Button>,
}

impl VirtualInput {
    /// Connect to `display` (a Wayland socket name; None = $WAYLAND_DISPLAY)
    /// and bind a virtual pointer to `output` (None: the only output, or an
    /// error when there are several).
    pub fn connect(
        display: Option<&str>,
        output: Option<&str>,
        bounds: Rc<Cell<Option<[f64; 4]>>>,
    ) -> Result<VirtualInput, String> {
        let conn = match display {
            Some(name) => {
                let dir = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?;
                let path = std::path::Path::new(&dir).join(name);
                let stream = std::os::unix::net::UnixStream::connect(&path)
                    .map_err(|e| format!("virtual input: cannot connect to {}: {e}", path.display()))?;
                Connection::from_socket(stream).map_err(|e| format!("virtual input: {e}"))?
            }
            None => Connection::connect_to_env().map_err(|e| format!("virtual input: {e}"))?,
        };
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        conn.display().get_registry(&qh, ());
        let mut state = Globals::default();
        queue.roundtrip(&mut state).map_err(|e| format!("virtual input: {e}"))?;
        queue.roundtrip(&mut state).map_err(|e| format!("virtual input: {e}"))?; // output names
        let seat = state.seat.clone().ok_or("virtual input: the compositor has no seat")?;
        let pm = state
            .pointer_manager
            .clone()
            .ok_or("virtual input: the compositor has no zwlr_virtual_pointer_manager_v1")?;
        let km = state
            .keyboard_manager
            .clone()
            .ok_or("virtual input: the compositor has no zwp_virtual_keyboard_manager_v1")?;
        let out = match output {
            Some(want) => state
                .outputs
                .iter()
                .find(|(_, n)| n.as_deref() == Some(want))
                .map(|(o, _)| o.clone())
                .ok_or_else(|| format!("virtual input: no output named {want}"))?,
            None if state.outputs.len() == 1 => state.outputs[0].0.clone(),
            None => {
                let names: Vec<String> = state.outputs.iter().filter_map(|(_, n)| n.clone()).collect();
                return Err(format!(
                    "virtual input: {} outputs ({}); set FREEFALL_INPUT_OUTPUT to the one Freefall drives",
                    names.len(),
                    names.join(", ")
                ));
            }
        };
        let pointer = if pm.version() >= 2 {
            pm.create_virtual_pointer_with_output(Some(&seat), Some(&out), &qh, ())
        } else {
            pm.create_virtual_pointer(Some(&seat), &qh, ())
        };
        let keyboard = km.create_virtual_keyboard(&seat, &qh, ());
        let mut v = VirtualInput {
            conn,
            queue,
            state,
            pointer,
            keyboard,
            keymap: Keymap::new(),
            uploaded: 0,
            bounds,
            started: Instant::now(),
            mods: 0,
            held_keys: Vec::new(),
            held_buttons: Vec::new(),
        };
        // Named keys a model uses, up front, so most batches never re-upload.
        for sym in [0xff0d, 0xff09, 0xff1b, 0xff08, 0xffff, 0xff51, 0xff52, 0xff53, 0xff54, 0xff55, 0xff56, 0xff50, 0xff57, 0x20] {
            v.keymap.add(sym);
        }
        v.upload()?;
        Ok(v)
    }

    fn now(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }

    fn upload(&mut self) -> Result<(), String> {
        let text = self.keymap.text();
        let dir = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?;
        let path = std::path::Path::new(&dir).join(format!("freefall-keymap-{}", std::process::id()));
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .map_err(|e| format!("virtual keyboard keymap: {e}"))?;
        std::fs::remove_file(&path).map_err(|e| format!("virtual keyboard keymap: {e}"))?;
        f.write_all(text.as_bytes())
            .and_then(|_| f.write_all(&[0]))
            .map_err(|e| format!("virtual keyboard keymap: {e}"))?;
        // WL_KEYBOARD_KEYMAP_FORMAT_XKB_V1 = 1; the size includes the NUL.
        self.keyboard.keymap(1, f.as_fd(), text.len() as u32 + 1);
        self.uploaded = self.keymap.codes.len();
        self.sync()
    }

    fn sync(&mut self) -> Result<(), String> {
        self.queue
            .roundtrip(&mut self.state)
            .map(|_| ())
            .map_err(|e| format!("virtual input: the compositor dropped the connection: {e}"))
    }

    fn key(&mut self, keysym: u32, press: bool) -> Result<(), String> {
        if self.keymap.add(keysym) {
            if !self.held_keys.is_empty() {
                // A new keymap while keys are down would leave them stuck.
                return Err("bad_command: a new key while others are held; release them first".into());
            }
            self.upload()?;
        }
        let code = self.keymap.codes[&keysym];
        let t = self.now();
        self.keyboard.key(t, code, press as u32);
        if let Some((bit, _)) = modifier_of(keysym) {
            if press {
                self.mods |= bit;
            } else {
                self.mods &= !bit;
            }
            self.keyboard.modifiers(self.mods, 0, 0, 0);
        }
        if press {
            self.held_keys.push(keysym);
        } else {
            self.held_keys.retain(|k| *k != keysym);
        }
        Ok(())
    }

    fn motion(&mut self, x: f64, y: f64) -> Result<(), String> {
        let [ox, oy, w, h] = self.bounds.get().ok_or("virtual input: no frame yet, so the screen size is unknown")?;
        let (rx, ry) = (x - ox, y - oy);
        if !(0.0..=w).contains(&rx) || !(0.0..=h).contains(&ry) {
            return Err(format!("bad_command: point {x:.0},{y:.0} is outside the captured area"));
        }
        // motion_absolute takes integers: scale the extent up so sub-point
        // positions on HiDPI screens are kept.
        const K: f64 = 16.0;
        let t = self.now();
        self.pointer.motion_absolute(
            t,
            (rx * K).round() as u32,
            (ry * K).round() as u32,
            (w * K).round() as u32,
            (h * K).round() as u32,
        );
        self.pointer.frame();
        Ok(())
    }

    fn button(&mut self, b: Button, press: bool) {
        let t = self.now();
        use wayland_client::protocol::wl_pointer::ButtonState;
        let state = if press { ButtonState::Pressed } else { ButtonState::Released };
        self.pointer.button(t, button_code(b), state);
        self.pointer.frame();
        if press {
            self.held_buttons.push(b);
        } else {
            self.held_buttons.retain(|x| *x != b);
        }
    }

    fn scroll(&mut self, x_button: u8, count: u32) {
        // X buttons 4/5 vertical (up/down), 6/7 horizontal (left/right).
        let axis = if x_button >= 6 { 1 } else { 0 };
        let sign: i32 = if x_button == 4 || x_button == 6 { -1 } else { 1 };
        use wayland_client::protocol::wl_pointer::{Axis, AxisSource};
        let a = if axis == 1 { Axis::HorizontalScroll } else { Axis::VerticalScroll };
        for _ in 0..count {
            let t = self.now();
            self.pointer.axis_source(AxisSource::Wheel);
            // One wheel notch: 15 units, one discrete step.
            self.pointer.axis_discrete(t, a, sign as f64 * 15.0, sign);
            self.pointer.frame();
        }
    }
}

impl Input for VirtualInput {
    fn name(&self) -> &'static str {
        "wayland-virtual-input"
    }

    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        if mode != Mode::Drive {
            return input::ElementsOnly.post(events, mode, target);
        }
        let result = (|| {
            let ops = input::ops(events)?;
            // Every key this batch needs goes into the keymap first, in one
            // upload: a new keymap while a modifier is down (ctrl+l) would
            // drop it.
            let mut grew = false;
            for op in &ops {
                if let Op::Key { keysym, .. } = op {
                    grew |= self.keymap.add(*keysym);
                }
            }
            if grew {
                if !self.held_keys.is_empty() {
                    return Err("bad_command: a new key while others are held; release them first".into());
                }
                self.upload()?;
            }
            for op in ops {
                match op {
                    Op::Motion { x, y } => self.motion(x, y)?,
                    Op::Button { button, press } => self.button(button, press),
                    Op::Scroll { x_button, count } => self.scroll(x_button, count),
                    Op::Key { keysym, press } => self.key(keysym, press)?,
                    Op::Sleep { ms } => {
                        self.sync()?;
                        std::thread::sleep(std::time::Duration::from_millis(ms))
                    }
                }
            }
            self.sync()
        })();
        match result {
            Ok(()) => Ok("hid-events"),
            Err(e) => {
                let _ = self.release_all();
                Err(e)
            }
        }
    }

    fn held(&self) -> Vec<String> {
        let mut out: Vec<String> = self.held_keys.iter().map(|k| format!("key 0x{k:x}")).collect();
        out.extend(self.held_buttons.iter().map(|b| format!("mouse {b:?}").to_lowercase()));
        out
    }

    fn release_all(&mut self) -> Result<Vec<String>, String> {
        let released = self.held();
        for b in self.held_buttons.clone() {
            self.button(b, false);
        }
        for k in self.held_keys.clone() {
            self.key(k, false)?;
        }
        self.sync()?;
        let _ = &self.conn;
        Ok(released)
    }
}

impl Drop for VirtualInput {
    fn drop(&mut self) {
        let _ = self.release_all();
        self.pointer.destroy();
        self.keyboard.destroy();
    }
}
