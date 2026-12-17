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
    window_pid: Option<u32>,
}

fn hyprctl_json(what: &str) -> Result<serde_json::Value, String> {
    let out = std::process::Command::new("hyprctl")
        .args([what, "-j"])
        .output()
        .map_err(|e| format!("hyprctl {what}: {e}"))?;
    if !out.status.success() {
        return Err(format!("hyprctl {what} failed: {}", String::from_utf8_lossy(&out.stderr)));
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("hyprctl {what}: {e}"))
}

/// The target window's `[x, y, w, h]` and the layout's `[x, y, w, h]`, in
/// Hyprland's global logical coordinates. Exactly one mapped window of the
/// pid, or an error (never a guess between two windows).
fn window_and_layout(pid: u32) -> Result<([f64; 4], [f64; 4]), String> {
    let clients = hyprctl_json("clients")?;
    let wins: Vec<&serde_json::Value> = clients
        .as_array()
        .ok_or("hyprctl clients: not a list")?
        .iter()
        .filter(|c| c["pid"].as_u64() == Some(pid as u64) && c["mapped"].as_bool() != Some(false) && c["hidden"].as_bool() != Some(true))
        .collect();
    let w = match wins.as_slice() {
        [one] => *one,
        [] => return Err(format!("virtual input: no window of pid {pid} on this desktop")),
        _ => return Err(format!("virtual input: {} windows of pid {pid}; drive needs exactly one", wins.len())),
    };
    let num = |v: &serde_json::Value| v.as_f64().ok_or("hyprctl: bad number");
    let win = [num(&w["at"][0])?, num(&w["at"][1])?, num(&w["size"][0])?, num(&w["size"][1])?];
    let monitors = hyprctl_json("monitors")?;
    // The pointer lands on whatever is shown at that spot: refuse unless the
    // target window is on a workspace a monitor is showing right now.
    let ws = w["workspace"]["id"].as_i64();
    let shown = monitors
        .as_array()
        .ok_or("hyprctl monitors: not a list")?
        .iter()
        .any(|m| m["activeWorkspace"]["id"].as_i64() == ws || m["specialWorkspace"]["id"].as_i64() == ws);
    if !shown {
        return Err(format!(
            "bad_command: the target window is on workspace {} which is not on screen; nothing was clicked",
            w["workspace"]["name"].as_str().unwrap_or("?")
        ));
    }
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for m in monitors.as_array().ok_or("hyprctl monitors: not a list")? {
        let scale = num(&m["scale"])?.max(0.1);
        let (mx, my) = (num(&m["x"])?, num(&m["y"])?);
        let (mw, mh) = (num(&m["width"])? / scale, num(&m["height"])? / scale);
        x0 = x0.min(mx);
        y0 = y0.min(my);
        x1 = x1.max(mx + mw);
        y1 = y1.max(my + mh);
    }
    if x1 <= x0 || y1 <= y0 {
        return Err("hyprctl monitors: no layout".into());
    }
    Ok((win, [x0, y0, x1 - x0, y1 - y0]))
}

impl VirtualInput {
    /// Connect to `display` (a Wayland socket name; None = $WAYLAND_DISPLAY)
    /// and bind a virtual pointer to `output` (None: the only output, or an
    /// error when there are several).
    /// `window_pid`: the captured stream is that app's window on the user's
    /// own Hyprland (Private mode, real desktop). Points are then mapped into
    /// the window's current place on the whole layout (read from hyprctl at
    /// each move), and the pointer is not bound to one output.
    pub fn connect(
        display: Option<&str>,
        output: Option<&str>,
        bounds: Rc<Cell<Option<[f64; 4]>>>,
        window_pid: Option<u32>,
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
        let pointer = if window_pid.is_some() {
            pm.create_virtual_pointer(Some(&seat), &qh, ())
        } else if pm.version() >= 2 {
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
            window_pid,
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

    /// Keys go to the focused window: on the user's desktop, refuse unless
    /// the target window has keyboard focus (they may have switched away).
    fn require_focus(&self) -> Result<(), String> {
        let Some(pid) = self.window_pid else { return Ok(()) };
        let active = hyprctl_json("activewindow")?;
        if active["pid"].as_u64() == Some(pid as u64) {
            Ok(())
        } else {
            Err("bad_command: the target window does not have keyboard focus; no key was sent".into())
        }
    }

    fn key(&mut self, keysym: u32, press: bool) -> Result<(), String> {
        if press {
            self.require_focus()?;
        }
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
        // The point in the extent the pointer moves over: the captured area
        // itself (a nested desktop, a fullscreen window), or the target
        // window's place on the whole layout.
        let (px, py, ew, eh) = match self.window_pid {
            None => (rx, ry, w, h),
            Some(pid) => {
                let (win, layout) = window_and_layout(pid)?;
                (
                    win[0] - layout[0] + rx / w * win[2],
                    win[1] - layout[1] + ry / h * win[3],
                    layout[2],
                    layout[3],
                )
            }
        };
        // motion_absolute takes integers: scale the extent up so sub-point
        // positions on HiDPI screens are kept.
        const K: f64 = 16.0;
        let t = self.now();
        self.pointer.motion_absolute(
            t,
            (px * K).round() as u32,
            (py * K).round() as u32,
            (ew * K).round() as u32,
            (eh * K).round() as u32,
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
