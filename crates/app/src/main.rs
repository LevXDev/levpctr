//! LevPCTR — Sleek English-Only 1080p @ 60 FPS Zero-Lag Remote Desktop & UAC Full-Control Deck.
#![windows_subsystem = "windows"]

mod gfx;
mod netcheck;

use gfx::*;
use levpctr_core::client::{self, ClientEvent};
use levpctr_core::codec;
use levpctr_core::config::{Config, generate_password};
use levpctr_core::crypto::SessionPrefs;
use levpctr_core::host::{self, HostEvent, HostServer};
use levpctr_core::input;
use levpctr_core::net::{self, NetworkInfo};
use levpctr_core::service::{self, ServiceState};
use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::mpsc::{self, Receiver as StdRx, Sender as StdTx};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCWSTR, w};

const WIN_W: i32 = 760;
const WIN_H: i32 = 532;

const WM_WAKE: u32 = WM_APP + 1;
const WM_SHOW_SELF: u32 = WM_APP + 2;

// Obsidian Carbon + Electric Indigo-Violet Palette
const BG: u32 = 0x090b10;
const FRAME: u32 = 0x202738;
const HEADER_LINE: u32 = 0x161c29;
const CARD: u32 = 0x10141e;
const CARD_BDR: u32 = 0x1f273a;
const SUB_CARD: u32 = 0x151b28;
const SUB_BDR: u32 = 0x263147;
const INPUT_BG: u32 = 0x0c1018;
const INPUT_FOCUS: u32 = 0x6366f1;
const INK: u32 = 0xf4f6fb;
const MUTED: u32 = 0x94a3b8;
const SUBTLE: u32 = 0x607089;
const INDIGO: u32 = 0x6366f1;
const INDIGO_HOV: u32 = 0x818cf8;
const INDIGO_SOFT: u32 = 0x1a1e3d;
const INDIGO_BDR: u32 = 0x3b4085;
const INDIGO_TEXT: u32 = 0xa5b4fc;
const GREEN: u32 = 0x22c55e;
const GREEN_SOFT: u32 = 0x0d281a;
const GREEN_BDR: u32 = 0x1b5235;
const GREEN_TEXT: u32 = 0x86efac;
const AMBER: u32 = 0xf59e0b;
const AMBER_BG: u32 = 0x241b0b;
const AMBER_BDR: u32 = 0x4f3b15;
const AMBER_TEXT: u32 = 0xfcd34d;
const RED_BG: u32 = 0x2c1317;
const RED_BDR: u32 = 0x5c232b;
const RED_TEXT: u32 = 0xfca5a5;
const BTN_BG: u32 = 0x1a2233;
const BTN_HOV: u32 = 0x242f46;
const BTN_BDR: u32 = 0x2d3a54;
const CLOSE_HOV: u32 = 0xd13438;

#[derive(Clone, Copy, PartialEq)]
enum AddrMode {
    Public,
    Mesh,
    Lan,
}

#[derive(Clone, Copy, PartialEq)]
enum FocusField {
    None,
    RemoteAddr,
    RemotePass,
}

#[derive(Clone, Copy, PartialEq)]
enum Hit {
    Min,
    Close,
    AddrMode(AddrMode),
    CopyAddr,
    ToggleHostPass,
    CopyHostPass,
    RegenHostPass,
    ToggleHost,
    ServiceAction,
    FieldAddr,
    FieldPass,
    ToggleClientPass,
    OptRes,
    OptFps,
    OptBitrate,
    OptAudio,
    Connect,
    SavedPeer(usize),
    FirewallFix,
}

enum UiMsg {
    Net(NetworkInfo),
    GpuReady(bool),
    Host(HostEvent),
    Client(ClientEvent),
    ServiceRefreshed(ServiceState),
    FirewallChecked(bool),
    FirewallFixed,
}

struct App {
    hwnd: HWND,
    dpi: i32,
    cfg: Config,
    net: NetworkInfo,
    addr_mode: AddrMode,
    svc_state: ServiceState,
    hw_gpu: Option<bool>,
    host_server: Option<HostServer>,
    host_peer: Option<String>,
    host_err: Option<String>,
    show_host_pw: bool,
    copied_hint: Option<String>,
    remote_addr: String,
    remote_pass: String,
    show_remote_pw: bool,
    focus: FocusField,
    client_status: Option<(bool, String)>,
    connecting: bool,
    needs_fw: bool,
    busy_action: bool,
    ui_rx: StdRx<UiMsg>,
    ui_tx: StdTx<UiMsg>,
    hits: Vec<(RECT, Hit)>,
    hover: Option<Hit>,
    h2_f: Font,
    bold_f: Font,
    mono_f: Font,
    small_f: Font,
    badge_f: Font,
    icon_f: Font,
}

thread_local!(static STATE: RefCell<Option<App>> = const { RefCell::new(None) });

fn op(rgb: u32) -> u32 {
    0xff00_0000 | (rgb & 0x00ff_ffff)
}

fn post_wake(hwnd_raw: isize) {
    unsafe {
        let _ = PostMessageW(Some(HWND(hwnd_raw as *mut c_void)), WM_WAKE, WPARAM(0), LPARAM(0));
    }
}

impl App {
    fn s(&self, v: i32) -> i32 {
        v * self.dpi / 96
    }

    fn redraw(&self) {
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
    }

    fn current_host_address(&self) -> String {
        let port = self.cfg.host_port;
        match self.addr_mode {
            AddrMode::Public => {
                if let Some(pub_ip) = &self.net.public_ip {
                    format!("{pub_ip}:{port}")
                } else {
                    format!("{}:{port}", self.net.lan_ip)
                }
            }
            AddrMode::Mesh => {
                if let Some(m) = &self.net.mesh_ip {
                    format!("{m}:{port}")
                } else {
                    String::from("No Mesh VPN detected")
                }
            }
            AddrMode::Lan => format!("{}:{port}", self.net.lan_ip),
        }
    }

    fn is_hosting_live(&self) -> bool {
        self.svc_state == ServiceState::Running || self.host_server.is_some()
    }

    fn start_local_host_if_needed(&mut self) {
        if self.svc_state == ServiceState::Running || !self.cfg.auto_host {
            self.host_server = None;
            return;
        }
        if self.host_server.is_some() {
            return;
        }
        let tx = self.ui_tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        let srv = HostServer::start(self.cfg.host_port, self.cfg.host_password.clone(), move |ev| {
            let _ = tx.send(UiMsg::Host(ev));
            post_wake(hwnd_raw);
        });
        self.host_server = Some(srv);
    }

    fn start_background_probes(&self) {
        let preview = std::env::var("LEVPCTR_PREVIEW").ok().as_deref() == Some("1");
        if preview {
            return;
        }
        let tx1 = self.ui_tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        let port = self.cfg.host_port;
        let upnp = self.cfg.upnp_enabled;
        std::thread::spawn(move || {
            let info = net::probe_network(port, upnp);
            let _ = tx1.send(UiMsg::Net(info));
            post_wake(hwnd_raw);
        });

        let tx2 = self.ui_tx.clone();
        std::thread::spawn(move || {
            let hw = codec::probe_hw_encoder_available();
            let _ = tx2.send(UiMsg::GpuReady(hw));
            post_wake(hwnd_raw);
        });

        let tx3 = self.ui_tx.clone();
        std::thread::spawn(move || {
            let needed = netcheck::needs_firewall_rule();
            let _ = tx3.send(UiMsg::FirewallChecked(needed));
            post_wake(hwnd_raw);
        });
    }

    fn drain_messages(&mut self) {
        let mut dirty = false;
        while let Ok(msg) = self.ui_rx.try_recv() {
            dirty = true;
            match msg {
                UiMsg::Net(info) => {
                    if info.mesh_ip.is_some() && !info.upnp_mapped {
                        self.addr_mode = AddrMode::Mesh;
                    } else if info.public_ip.is_some() {
                        self.addr_mode = AddrMode::Public;
                    } else {
                        self.addr_mode = AddrMode::Lan;
                    }
                    self.net = info;
                }
                UiMsg::GpuReady(hw) => self.hw_gpu = Some(hw),
                UiMsg::Host(ev) => match ev {
                    HostEvent::Listening { .. } => self.host_err = None,
                    HostEvent::ClientConnected { peer } => self.host_peer = Some(peer),
                    HostEvent::ClientDisconnected => self.host_peer = None,
                    HostEvent::Error(e) => self.host_err = Some(e),
                },
                UiMsg::Client(ev) => match ev {
                    ClientEvent::Connecting(addr) => {
                        self.connecting = true;
                        self.client_status = Some((false, format!("Connecting to {addr}...")));
                    }
                    ClientEvent::Connected { host_name, uac_ready, hw_encoder } => {
                        self.connecting = false;
                        self.cfg.remember_peer(&host_name, &self.remote_addr);
                        let enc = if hw_encoder { "GPU" } else { "CPU" };
                        let uac = if uac_ready { "UAC Full Access" } else { "Standard" };
                        self.client_status = Some((false, format!("Live: {host_name} ({enc} · {uac})")));
                    }
                    ClientEvent::Disconnected(err) => {
                        self.connecting = false;
                        self.client_status = err.map(|e| (true, e));
                    }
                },
                UiMsg::ServiceRefreshed(st) => {
                    self.busy_action = false;
                    self.svc_state = st;
                    if st == ServiceState::Running {
                        self.host_server = None;
                        self.host_err = None;
                    } else {
                        self.start_local_host_if_needed();
                    }
                }
                UiMsg::FirewallChecked(needed) => self.needs_fw = needed,
                UiMsg::FirewallFixed => {
                    self.busy_action = false;
                    let tx = self.ui_tx.clone();
                    let hwnd_raw = self.hwnd.0 as isize;
                    std::thread::spawn(move || {
                        let _ = tx.send(UiMsg::FirewallChecked(netcheck::needs_firewall_rule()));
                        post_wake(hwnd_raw);
                    });
                }
            }
        }
        if dirty {
            self.redraw();
        }
    }

    fn start_connect(&mut self) {
        if self.connecting {
            return;
        }
        let addr = self.remote_addr.trim().to_owned();
        let pass = self.remote_pass.trim().to_owned();
        if addr.is_empty() {
            self.client_status = Some((true, String::from("Enter the Home PC IP:Port address first.")));
            self.focus = FocusField::RemoteAddr;
            self.redraw();
            return;
        }
        if pass.is_empty() {
            self.client_status = Some((true, String::from("Enter the Home PC access password.")));
            self.focus = FocusField::RemotePass;
            self.redraw();
            return;
        }

        let prefs = SessionPrefs {
            max_width: if self.cfg.native_res { 0 } else { 1920 },
            max_height: if self.cfg.native_res { 0 } else { 1080 },
            fps: self.cfg.target_fps,
            bitrate_mbps: self.cfg.bitrate_mbps,
            audio: self.cfg.audio_enabled,
        };
        let tx = self.ui_tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        self.connecting = true;
        self.client_status = Some((false, format!("Connecting to {addr}...")));
        client::connect_and_open_viewer(addr, pass, prefs, move |ev| {
            let _ = tx.send(UiMsg::Client(ev));
            post_wake(hwnd_raw);
        });
        self.redraw();
    }

    fn handle_char(&mut self, ch: char) {
        if ch == '\r' || ch == '\n' {
            if self.focus == FocusField::RemoteAddr {
                self.focus = FocusField::RemotePass;
                self.redraw();
            } else if self.focus == FocusField::RemotePass {
                self.start_connect();
            }
            return;
        }
        if ch == '\t' {
            self.focus = match self.focus {
                FocusField::RemoteAddr => FocusField::RemotePass,
                _ => FocusField::RemoteAddr,
            };
            self.redraw();
            return;
        }
        if ch == '\u{08}' {
            match self.focus {
                FocusField::RemoteAddr => {
                    self.remote_addr.pop();
                }
                FocusField::RemotePass => {
                    self.remote_pass.pop();
                }
                FocusField::None => return,
            }
            self.redraw();
            return;
        }
        if ch == '\u{16}' {
            // Ctrl+V paste
            if let Some(clip) = input::get_clipboard_text() {
                let clean: String = clip.chars().filter(|c| !c.is_control()).take(64).collect();
                match self.focus {
                    FocusField::RemoteAddr => self.remote_addr.push_str(&clean),
                    FocusField::RemotePass => self.remote_pass.push_str(&clean),
                    FocusField::None => return,
                }
                self.redraw();
            }
            return;
        }
        if ch == '\u{01}' {
            // Ctrl+A clear field quickly
            match self.focus {
                FocusField::RemoteAddr => self.remote_addr.clear(),
                FocusField::RemotePass => self.remote_pass.clear(),
                FocusField::None => return,
            }
            self.redraw();
            return;
        }
        if ch.is_control() {
            return;
        }
        match self.focus {
            FocusField::RemoteAddr if self.remote_addr.len() < 48 => self.remote_addr.push(ch),
            FocusField::RemotePass if self.remote_pass.len() < 32 => self.remote_pass.push(ch),
            _ => return,
        }
        self.redraw();
    }

    fn click(&mut self, h: Hit) {
        self.copied_hint = None;
        match h {
            Hit::Min => unsafe {
                let _ = ShowWindow(self.hwnd, SW_MINIMIZE);
            },
            Hit::Close => unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            },
            Hit::AddrMode(m) => {
                self.addr_mode = m;
                self.redraw();
            }
            Hit::CopyAddr => {
                let addr = self.current_host_address();
                if !addr.starts_with("No ") {
                    input::set_clipboard_text(&addr);
                    self.copied_hint = Some(String::from("Address copied!"));
                }
                self.redraw();
            }
            Hit::ToggleHostPass => {
                self.show_host_pw = !self.show_host_pw;
                self.redraw();
            }
            Hit::CopyHostPass => {
                input::set_clipboard_text(&self.cfg.host_password);
                self.copied_hint = Some(String::from("Password copied!"));
                self.redraw();
            }
            Hit::RegenHostPass => {
                let pw = generate_password();
                self.cfg.host_password = pw.clone();
                let _ = self.cfg.save();
                if let Some(srv) = &self.host_server {
                    srv.update_password(pw);
                }
                self.copied_hint = Some(String::from("New password generated"));
                self.redraw();
            }
            Hit::ToggleHost => {
                if self.svc_state == ServiceState::Running {
                    self.copied_hint = Some(String::from("Managed by SYSTEM Service (always-on)"));
                } else if self.host_server.is_some() {
                    self.host_server = None;
                    self.cfg.auto_host = false;
                    let _ = self.cfg.save();
                } else {
                    self.cfg.auto_host = true;
                    let _ = self.cfg.save();
                    self.start_local_host_if_needed();
                }
                self.redraw();
            }
            Hit::ServiceAction if !self.busy_action => {
                self.busy_action = true;
                let uninstall = self.svc_state == ServiceState::Running;
                if !uninstall {
                    // Release user-mode port before SYSTEM service binds it
                    self.host_server = None;
                }
                let tx = self.ui_tx.clone();
                let hwnd_raw = self.hwnd.0 as isize;
                std::thread::spawn(move || {
                    let arg = if uninstall { "--uninstall-service" } else { "--install-service" };
                    let _ = netcheck::run_self_elevated(arg);
                    std::thread::sleep(std::time::Duration::from_millis(600));
                    let _ = tx.send(UiMsg::ServiceRefreshed(service::query_service_state()));
                    post_wake(hwnd_raw);
                });
                self.redraw();
            }
            Hit::FieldAddr => {
                self.focus = FocusField::RemoteAddr;
                self.redraw();
            }
            Hit::FieldPass => {
                self.focus = FocusField::RemotePass;
                self.redraw();
            }
            Hit::ToggleClientPass => {
                self.show_remote_pw = !self.show_remote_pw;
                self.redraw();
            }
            Hit::OptRes => {
                self.cfg.native_res = !self.cfg.native_res;
                let _ = self.cfg.save();
                self.redraw();
            }
            Hit::OptFps => {
                self.cfg.target_fps = if self.cfg.target_fps == 60 { 120 } else { 60 };
                let _ = self.cfg.save();
                self.redraw();
            }
            Hit::OptBitrate => {
                self.cfg.bitrate_mbps = match self.cfg.bitrate_mbps {
                    8 => 12,
                    12 => 20,
                    _ => 8,
                };
                let _ = self.cfg.save();
                self.redraw();
            }
            Hit::OptAudio => {
                self.cfg.audio_enabled = !self.cfg.audio_enabled;
                let _ = self.cfg.save();
                self.redraw();
            }
            Hit::Connect => self.start_connect(),
            Hit::SavedPeer(idx) => {
                if let Some(p) = self.cfg.saved_peers.get(idx) {
                    self.remote_addr = p.address.clone();
                    self.focus = FocusField::RemotePass;
                    self.redraw();
                }
            }
            Hit::FirewallFix if !self.busy_action => {
                self.busy_action = true;
                let tx = self.ui_tx.clone();
                let hwnd_raw = self.hwnd.0 as isize;
                std::thread::spawn(move || {
                    let _ = netcheck::allow_in_firewall();
                    let _ = tx.send(UiMsg::FirewallFixed);
                    post_wake(hwnd_raw);
                });
                self.redraw();
            }
            _ => {}
        }
    }

    fn paint(&mut self, dc: HDC) {
        let (w, h) = (self.s(WIN_W), self.s(WIN_H));
        let surf = Surface::new(dc, w, h);
        let c = Canvas::new(&surf);
        self.hits.clear();

        // Background + hairline border
        c.fill(&rect(0, 0, w, h), BG);
        c.stroke_round(&rect(0, 0, w - 1, h - 1), self.s(12), 1.0, op(FRAME));

        // ── Top Bar ──
        let hdr_h = self.s(52);
        c.fill(&rect(1, hdr_h, w - 2, 1), HEADER_LINE);
        c.logo(self.s(18), self.s(13), self.s(26));
        c.text("LevPCTR", &rect(self.s(52), self.s(14), self.s(86), self.s(24)), &self.h2_f, INK, LEFT);

        let badge = rect(self.s(132), self.s(16), self.s(140), self.s(20));
        c.round(&badge, self.s(10), op(INDIGO_SOFT));
        c.stroke_round(&badge, self.s(10), 1.0, op(INDIGO_BDR));
        c.text("1080p · 60 FPS · E2E", &badge, &self.badge_f, INDIGO_TEXT, CENTER);

        // Live UAC Service badge in header
        let uac_on = self.svc_state == ServiceState::Running;
        let svc_pill = rect(w - self.s(260), self.s(15), self.s(170), self.s(22));
        c.round(&svc_pill, self.s(11), op(if uac_on { GREEN_SOFT } else { SUB_CARD }));
        c.stroke_round(&svc_pill, self.s(11), 1.0, op(if uac_on { GREEN_BDR } else { SUB_BDR }));
        c.circle(svc_pill.left + self.s(12), svc_pill.top + self.s(11), self.s(4), op(if uac_on { GREEN } else { AMBER }));
        c.text(
            if uac_on { "UAC Full Access: ON" } else { "Standard User Mode" },
            &rect(svc_pill.left + self.s(20), svc_pill.top, svc_pill.right - svc_pill.left - self.s(24), self.s(22)),
            &self.badge_f,
            if uac_on { GREEN_TEXT } else { MUTED },
            LEFT,
        );

        let min_r = rect(w - self.s(76), self.s(13), self.s(30), self.s(26));
        if self.hover == Some(Hit::Min) {
            c.round(&min_r, self.s(6), op(BTN_HOV));
        }
        c.text("\u{E921}", &min_r, &self.icon_f, MUTED, CENTER);
        self.hits.push((min_r, Hit::Min));

        let cls_r = rect(w - self.s(42), self.s(13), self.s(30), self.s(26));
        if self.hover == Some(Hit::Close) {
            c.round(&cls_r, self.s(6), op(CLOSE_HOV));
        }
        c.text("\u{E8BB}", &cls_r, &self.icon_f, if self.hover == Some(Hit::Close) { INK } else { MUTED }, CENTER);
        self.hits.push((cls_r, Hit::Close));

        // ── Two-Column Command Deck ──
        let col_y = self.s(68);
        let col_h = self.s(404);
        let left_r = rect(self.s(22), col_y, self.s(350), col_h);
        let right_r = rect(left_r.right + self.s(16), col_y, w - left_r.right - self.s(38), col_h);

        self.paint_host_panel(&c, &left_r);
        self.paint_client_panel(&c, &right_r);

        // ── Bottom Telemetry & Firewall Bar ──
        let bot_y = col_y + col_h + self.s(12);
        let gpu_txt = match self.hw_gpu {
            Some(true) => "GPU Hardware H.264 Ready (NVENC / DXVA)",
            Some(false) => "Low-Latency H.264 Engine Ready",
            None => "Probing GPU encoder...",
        };
        c.text(
            &format!("{gpu_txt}  ·  X25519 + ChaCha20-Poly1305"),
            &rect(self.s(24), bot_y, w - self.s(200), self.s(32)),
            &self.small_f,
            SUBTLE,
            LEFT,
        );

        if self.needs_fw {
            let fw_r = rect(w - self.s(164), bot_y + self.s(2), self.s(142), self.s(28));
            let hov = self.hover == Some(Hit::FirewallFix);
            c.round(&fw_r, self.s(8), op(if hov { 0xfbbf24 } else { AMBER }));
            c.text("Allow in Firewall", &fw_r, &self.badge_f, 0x1a1203, CENTER);
            self.hits.push((fw_r, Hit::FirewallFix));
        } else {
            let ok_r = rect(w - self.s(154), bot_y + self.s(4), self.s(132), self.s(24));
            c.round(&ok_r, self.s(12), op(GREEN_SOFT));
            c.stroke_round(&ok_r, self.s(12), 1.0, op(GREEN_BDR));
            c.text("Firewall Allowed", &ok_r, &self.badge_f, GREEN_TEXT, CENTER);
        }

        surf.copy_to(dc, 0, 0);
    }

    fn paint_host_panel(&mut self, c: &Canvas, card: &RECT) {
        c.round(card, self.s(14), op(CARD));
        c.stroke_round(card, self.s(14), 1.0, op(CARD_BDR));

        let pad = self.s(18);
        let x = card.left + pad;
        let cw = card.right - card.left - pad * 2;

        // Panel Header + Online status toggle
        c.text("THIS PC (HOME HOST)", &rect(x, card.top + self.s(16), self.s(175), self.s(20)), &self.badge_f, INDIGO_TEXT, LEFT);
        let live = self.is_hosting_live();
        let st_lbl = if let Some(peer) = &self.host_peer {
            format!("● Controlled ({peer})")
        } else if live {
            String::from("● Online")
        } else {
            String::from("● Paused")
        };
        let sw = (c.text_width(&st_lbl, &self.badge_f) + self.s(20)).min(self.s(132));
        let st_r = rect(card.right - pad - sw, card.top + self.s(14), sw, self.s(24));
        c.round(&st_r, self.s(12), op(if live { GREEN_SOFT } else { AMBER_BG }));
        c.stroke_round(&st_r, self.s(12), 1.0, op(if live { GREEN_BDR } else { AMBER_BDR }));
        c.text(&st_lbl, &st_r, &self.badge_f, if live { GREEN_TEXT } else { AMBER_TEXT }, CENTER);
        self.hits.push((st_r, Hit::ToggleHost));

        // Connection Address Box
        c.text("Connection Address", &rect(x, card.top + self.s(48), cw, self.s(18)), &self.small_f, MUTED, LEFT);
        let addr_box = rect(x, card.top + self.s(70), cw, self.s(44));
        c.round(&addr_box, self.s(10), op(SUB_CARD));
        c.stroke_round(&addr_box, self.s(10), 1.0, op(SUB_BDR));

        let copy_w = self.s(64);
        let copy_r = rect(addr_box.right - copy_w - self.s(6), addr_box.top + self.s(7), copy_w, self.s(30));
        let addr_txt = self.current_host_address();
        c.text(&addr_txt, &rect(addr_box.left + self.s(12), addr_box.top, cw - copy_w - self.s(24), self.s(44)), &self.mono_f, INK, LEFT);
        let hov = self.hover == Some(Hit::CopyAddr);
        c.round(&copy_r, self.s(7), op(if hov { INDIGO_HOV } else { INDIGO }));
        c.text("Copy", &copy_r, &self.badge_f, INK, CENTER);
        self.hits.push((copy_r, Hit::CopyAddr));

        // Endpoint selector tabs: Public (UPnP) | Mesh (Tailscale) | LAN
        let my = card.top + self.s(122);
        let mw = (cw - self.s(12)) / 3;
        let modes = [
            (AddrMode::Public, if self.net.upnp_mapped { "Public (UPnP)" } else { "Public IP" }),
            (AddrMode::Mesh, "Mesh VPN"),
            (AddrMode::Lan, "LAN IP"),
        ];
        for (i, (m, lbl)) in modes.iter().enumerate() {
            let r = rect(x + (i as i32) * (mw + self.s(6)), my, mw, self.s(24));
            let active = self.addr_mode == *m;
            let h = self.hover == Some(Hit::AddrMode(*m));
            c.round(&r, self.s(7), op(if active { INDIGO_SOFT } else if h { BTN_HOV } else { INPUT_BG }));
            c.stroke_round(&r, self.s(7), 1.0, op(if active { INDIGO_BDR } else { SUB_BDR }));
            c.text(lbl, &r, &self.badge_f, if active { INDIGO_TEXT } else { MUTED }, CENTER);
            self.hits.push((r, Hit::AddrMode(*m)));
        }

        // UPnP / Mesh connectivity status hint
        let net_hint = if self.net.upnp_mapped {
            (GREEN_TEXT, format!("UPnP Active — Router Port {} Open for Café Access", self.cfg.host_port))
        } else if self.net.mesh_ip.is_some() {
            (GREEN_TEXT, String::from("Tailscale / Mesh IP Ready — Zero-Config Café Access"))
        } else {
            (SUBTLE, format!("Forward TCP {} on router or use Tailscale for café Wi-Fi", self.cfg.host_port))
        };
        c.text(&net_hint.1, &rect(x, my + self.s(30), cw, self.s(18)), &self.small_f, net_hint.0, LEFT);

        // Access Password Box
        let py = card.top + self.s(182);
        c.text("Access Password (Required to Connect)", &rect(x, py, cw, self.s(18)), &self.small_f, MUTED, LEFT);
        let pw_box = rect(x, py + self.s(22), cw, self.s(42));
        c.round(&pw_box, self.s(10), op(SUB_CARD));
        c.stroke_round(&pw_box, self.s(10), 1.0, op(SUB_BDR));

        let shown_pw = if self.show_host_pw { self.cfg.host_password.clone() } else { "••••••••".to_owned() };
        let b_new = rect(pw_box.right - self.s(50), pw_box.top + self.s(7), self.s(44), self.s(28));
        let b_cpy = rect(b_new.left - self.s(50), pw_box.top + self.s(7), self.s(44), self.s(28));
        let b_eye = rect(b_cpy.left - self.s(50), pw_box.top + self.s(7), self.s(44), self.s(28));

        c.text(&shown_pw, &rect(pw_box.left + self.s(12), pw_box.top, b_eye.left - pw_box.left - self.s(16), self.s(42)), &self.mono_f, INDIGO_TEXT, LEFT);

        for (r, lbl, hid) in [
            (b_eye, if self.show_host_pw { "Hide" } else { "Show" }, Hit::ToggleHostPass),
            (b_cpy, "Copy", Hit::CopyHostPass),
            (b_new, "New", Hit::RegenHostPass),
        ] {
            c.round(&r, self.s(6), op(if self.hover == Some(hid) { BTN_HOV } else { BTN_BG }));
            c.stroke_round(&r, self.s(6), 1.0, op(BTN_BDR));
            c.text(lbl, &r, &self.badge_f, INK, CENTER);
            self.hits.push((r, hid));
        }

        // UAC Full-Access SYSTEM Service Card
        let sy = card.top + self.s(262);
        let uac_on = self.svc_state == ServiceState::Running;
        let svc_box = rect(x, sy, cw, self.s(106));
        c.round(&svc_box, self.s(12), op(if uac_on { GREEN_SOFT } else { SUB_CARD }));
        c.stroke_round(&svc_box, self.s(12), 1.0, op(if uac_on { GREEN_BDR } else { INDIGO_BDR }));

        c.text(
            if uac_on { "UAC & Lock Screen Control Active" } else { "Enable Full UAC Permission Control" },
            &rect(x + self.s(14), sy + self.s(12), cw - self.s(28), self.s(20)),
            &self.bold_f,
            if uac_on { GREEN_TEXT } else { INK },
            LEFT,
        );
        c.text(
            if uac_on {
                "SYSTEM active — click UAC 'Yes' & Lock Screen remotely."
            } else {
                "Install SYSTEM Service to click UAC 'Yes' & unlock PC."
            },
            &rect(x + self.s(14), sy + self.s(34), cw - self.s(28), self.s(20)),
            &self.small_f,
            MUTED,
            LEFT,
        );

        let act_r = rect(x + self.s(14), sy + self.s(62), cw - self.s(28), self.s(32));
        let act_hov = self.hover == Some(Hit::ServiceAction);
        if uac_on {
            c.round(&act_r, self.s(8), op(if act_hov { BTN_HOV } else { BTN_BG }));
            c.stroke_round(&act_r, self.s(8), 1.0, op(BTN_BDR));
            c.text(
                if self.busy_action { "Updating Service..." } else { "Uninstall UAC Service" },
                &act_r,
                &self.small_f,
                MUTED,
                CENTER,
            );
        } else {
            c.round(&act_r, self.s(8), op(if act_hov { INDIGO_HOV } else { INDIGO }));
            c.text(
                if self.busy_action { "Installing Service..." } else { "Install UAC Full-Access Service" },
                &act_r,
                &self.bold_f,
                INK,
                CENTER,
            );
        }
        self.hits.push((act_r, Hit::ServiceAction));

        // Bottom subtle feedback
        let foot = rect(x, card.bottom - self.s(28), cw, self.s(20));
        if let Some(err) = &self.host_err {
            c.text(err, &foot, &self.small_f, RED_TEXT, CENTER);
        } else if let Some(msg) = &self.copied_hint {
            c.text(msg, &foot, &self.small_f, GREEN_TEXT, CENTER);
        }
    }

    fn paint_client_panel(&mut self, c: &Canvas, card: &RECT) {
        c.round(card, self.s(14), op(CARD));
        c.stroke_round(card, self.s(14), 1.0, op(CARD_BDR));

        let pad = self.s(18);
        let x = card.left + pad;
        let cw = card.right - card.left - pad * 2;

        c.text("CONNECT TO REMOTE PC", &rect(x, card.top + self.s(16), cw, self.s(20)), &self.badge_f, INDIGO_TEXT, LEFT);

        // Remote Address input
        c.text("Home PC Address (IP:Port)", &rect(x, card.top + self.s(48), cw, self.s(18)), &self.small_f, MUTED, LEFT);
        let addr_r = rect(x, card.top + self.s(70), cw, self.s(40));
        let addr_focused = self.focus == FocusField::RemoteAddr;
        c.round(&addr_r, self.s(9), op(INPUT_BG));
        c.stroke_round(&addr_r, self.s(9), if addr_focused { 1.6 } else { 1.0 }, op(if addr_focused { INPUT_FOCUS } else { SUB_BDR }));
        let (addr_disp, addr_col) = if self.remote_addr.is_empty() {
            (if addr_focused { "|".to_owned() } else { String::from("e.g. 105.158.12.34:48210") }, SUBTLE)
        } else {
            (if addr_focused { format!("{}|", self.remote_addr) } else { self.remote_addr.clone() }, INK)
        };
        c.text(&addr_disp, &rect(addr_r.left + self.s(12), addr_r.top, cw - self.s(24), self.s(40)), &self.mono_f, addr_col, LEFT);
        self.hits.push((addr_r, Hit::FieldAddr));

        // Remote Password input
        let py = card.top + self.s(122);
        c.text("Access Password", &rect(x, py, cw, self.s(18)), &self.small_f, MUTED, LEFT);
        let pass_r = rect(x, py + self.s(22), cw, self.s(40));
        let pass_focused = self.focus == FocusField::RemotePass;
        c.round(&pass_r, self.s(9), op(INPUT_BG));
        c.stroke_round(&pass_r, self.s(9), if pass_focused { 1.6 } else { 1.0 }, op(if pass_focused { INPUT_FOCUS } else { SUB_BDR }));

        let eye_r = rect(pass_r.right - self.s(54), pass_r.top + self.s(6), self.s(48), self.s(28));
        let (pw_disp, pw_col) = if self.remote_pass.is_empty() {
            (if pass_focused { "|".to_owned() } else { String::from("Enter Home PC password") }, SUBTLE)
        } else {
            let masked = if self.show_remote_pw {
                self.remote_pass.clone()
            } else {
                "•".repeat(self.remote_pass.chars().count())
            };
            (if pass_focused { format!("{masked}|") } else { masked }, INK)
        };
        c.text(&pw_disp, &rect(pass_r.left + self.s(12), pass_r.top, eye_r.left - pass_r.left - self.s(16), self.s(40)), &self.mono_f, pw_col, LEFT);
        self.hits.push((rect(pass_r.left, pass_r.top, eye_r.left - pass_r.left, self.s(40)), Hit::FieldPass));

        c.round(&eye_r, self.s(6), op(if self.hover == Some(Hit::ToggleClientPass) { BTN_HOV } else { BTN_BG }));
        c.stroke_round(&eye_r, self.s(6), 1.0, op(BTN_BDR));
        c.text(if self.show_remote_pw { "Hide" } else { "Show" }, &eye_r, &self.badge_f, INK, CENTER);
        self.hits.push((eye_r, Hit::ToggleClientPass));

        // Zero-Lag Stream Presets Row
        let oy = card.top + self.s(198);
        c.text("Stream Profile (Low Latency)", &rect(x, oy, cw, self.s(18)), &self.small_f, MUTED, LEFT);
        let pill_y = oy + self.s(22);
        let pw4 = (cw - self.s(18)) / 4;
        let opts: [(String, bool, Hit); 4] = [
            (if self.cfg.native_res { String::from("Native") } else { String::from("1080p") }, true, Hit::OptRes),
            (format!("{} FPS", self.cfg.target_fps), true, Hit::OptFps),
            (format!("{} Mbps", self.cfg.bitrate_mbps), true, Hit::OptBitrate),
            (if self.cfg.audio_enabled { String::from("Audio ON") } else { String::from("Muted") }, self.cfg.audio_enabled, Hit::OptAudio),
        ];
        for (i, (lbl, act, hid)) in opts.iter().enumerate() {
            let r = rect(x + (i as i32) * (pw4 + self.s(6)), pill_y, pw4, self.s(28));
            let hov = self.hover == Some(*hid);
            c.round(&r, self.s(7), op(if *act { if hov { 0x262b57 } else { INDIGO_SOFT } } else if hov { BTN_HOV } else { SUB_CARD }));
            c.stroke_round(&r, self.s(7), 1.0, op(if *act { INDIGO_BDR } else { SUB_BDR }));
            c.text(lbl, &r, &self.badge_f, if *act { INDIGO_TEXT } else { MUTED }, CENTER);
            self.hits.push((r, *hid));
        }

        // Primary Connect Button
        let cta_r = rect(x, card.top + self.s(262), cw, self.s(44));
        let cta_hov = self.hover == Some(Hit::Connect);
        c.round(&cta_r, self.s(10), op(if cta_hov { INDIGO_HOV } else { INDIGO }));
        c.text(
            if self.connecting { "Connecting (Encrypted)..." } else { "Connect & Control  (1080p 60fps)" },
            &cta_r,
            &self.bold_f,
            INK,
            CENTER,
        );
        self.hits.push((cta_r, Hit::Connect));

        // Client connection status OR Saved Quick-Connect PCs
        let sy = card.top + self.s(316);
        if let Some((is_err, txt)) = &self.client_status {
            let sr = rect(x, sy, cw, self.s(26));
            c.round(&sr, self.s(7), op(if *is_err { RED_BG } else { GREEN_SOFT }));
            c.stroke_round(&sr, self.s(7), 1.0, op(if *is_err { RED_BDR } else { GREEN_BDR }));
            c.text(txt, &sr, &self.small_f, if *is_err { RED_TEXT } else { GREEN_TEXT }, CENTER);
        } else if !self.cfg.saved_peers.is_empty() {
            c.text("Recent PCs (Click to Fill)", &rect(x, sy, cw, self.s(18)), &self.small_f, MUTED, LEFT);
            let show = self.cfg.saved_peers.len().min(2);
            let bw = (cw - self.s(8)) / 2;
            for i in 0..show {
                let p = &self.cfg.saved_peers[i];
                let r = rect(x + (i as i32) * (bw + self.s(8)), sy + self.s(22), bw, self.s(38));
                let hov = self.hover == Some(Hit::SavedPeer(i));
                c.round(&r, self.s(8), op(if hov { BTN_HOV } else { SUB_CARD }));
                c.stroke_round(&r, self.s(8), 1.0, op(SUB_BDR));
                c.text(&p.name, &rect(r.left + self.s(10), r.top + self.s(3), bw - self.s(20), self.s(16)), &self.badge_f, INK, LEFT);
                c.text(&p.address, &rect(r.left + self.s(10), r.top + self.s(19), bw - self.s(20), self.s(15)), &self.small_f, SUBTLE, LEFT);
                self.hits.push((r, Hit::SavedPeer(i)));
            }
        } else {
            let tip_r = rect(x, sy + self.s(4), cw, self.s(54));
            c.round(&tip_r, self.s(9), op(SUB_CARD));
            c.stroke_round(&tip_r, self.s(9), 1.0, op(SUB_BDR));
            c.text(
                "Pro Tip: Zero-Lag Café Access",
                &rect(tip_r.left + self.s(12), tip_r.top + self.s(7), cw - self.s(24), self.s(18)),
                &self.badge_f,
                INDIGO_TEXT,
                LEFT,
            );
            c.text(
                "Use Public IP (auto UPnP) or Tailscale IP for direct P2P control.",
                &rect(tip_r.left + self.s(12), tip_r.top + self.s(26), cw - self.s(24), self.s(20)),
                &self.small_f,
                MUTED,
                LEFT,
            );
        }
    }
}

fn bring_to_front(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = unsafe { BeginPaint(hwnd, &mut ps) };
            STATE.with(|s| {
                if let Some(app) = s.borrow_mut().as_mut() {
                    app.paint(dc);
                }
            });
            let _ = unsafe { EndPaint(hwnd, &ps) };
            return LRESULT(0);
        }
        WM_PRINTCLIENT => {
            let dc = HDC(wp.0 as *mut c_void);
            STATE.with(|s| {
                if let Some(app) = s.borrow_mut().as_mut() {
                    app.paint(dc);
                }
            });
            return LRESULT(0);
        }
        WM_WAKE => {
            STATE.with(|s| {
                if let Some(app) = s.borrow_mut().as_mut() {
                    app.drain_messages();
                }
            });
            return LRESULT(0);
        }
        WM_SHOW_SELF => {
            bring_to_front(hwnd);
            return LRESULT(0);
        }
        WM_CHAR => {
            if let Some(ch) = char::from_u32(wp.0 as u32) {
                STATE.with(|s| {
                    if let Some(app) = s.borrow_mut().as_mut() {
                        app.handle_char(ch);
                    }
                });
            }
            return LRESULT(0);
        }
        WM_NCHITTEST => {
            let mut pt = POINT { x: (lp.0 & 0xffff) as i16 as i32, y: ((lp.0 >> 16) & 0xffff) as i16 as i32 };
            let _ = unsafe { ScreenToClient(hwnd, &mut pt) };
            let is_drag = STATE.with(|s| {
                s.borrow().as_ref().is_some_and(|app| {
                    pt.y < app.s(52) && !app.hits.iter().any(|(r, _)| hit(r, pt.x, pt.y))
                })
            });
            if is_drag {
                return LRESULT(HTCAPTION as isize);
            }
        }
        WM_MOUSEMOVE => {
            let (x, y) = ((lp.0 & 0xffff) as i16 as i32, ((lp.0 >> 16) & 0xffff) as i16 as i32);
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            let _ = unsafe { TrackMouseEvent(&mut tme) };
            STATE.with(|s| {
                if let Some(app) = s.borrow_mut().as_mut() {
                    let next = app.hits.iter().find(|(r, _)| hit(r, x, y)).map(|(_, h)| *h);
                    if next != app.hover {
                        app.hover = next;
                        app.redraw();
                    }
                    let cursor = match next {
                        Some(Hit::FieldAddr | Hit::FieldPass) => IDC_IBEAM,
                        Some(_) => IDC_HAND,
                        None => IDC_ARROW,
                    };
                    unsafe {
                        if let Ok(c) = LoadCursorW(None, cursor) {
                            SetCursor(Some(c));
                        }
                    }
                }
            });
            return LRESULT(0);
        }
        WM_MOUSELEAVE => {
            STATE.with(|s| {
                if let Some(app) = s.borrow_mut().as_mut()
                    && app.hover.take().is_some()
                {
                    app.redraw();
                }
            });
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            let (x, y) = ((lp.0 & 0xffff) as i16 as i32, ((lp.0 >> 16) & 0xffff) as i16 as i32);
            STATE.with(|s| {
                if let Some(app) = s.borrow_mut().as_mut() {
                    if let Some(h) = app.hits.iter().find(|(r, _)| hit(r, x, y)).map(|(_, h)| *h) {
                        app.click(h);
                    } else if app.focus != FocusField::None {
                        app.focus = FocusField::None;
                        app.redraw();
                    }
                }
            });
            return LRESULT(0);
        }
        WM_SETCURSOR => {
            if (lp.0 & 0xffff) as u32 == HTCLIENT {
                let cur = STATE.with(|s| match s.borrow().as_ref().and_then(|a| a.hover) {
                    Some(Hit::FieldAddr | Hit::FieldPass) => IDC_IBEAM,
                    Some(_) => IDC_HAND,
                    None => IDC_ARROW,
                });
                unsafe {
                    if let Ok(c) = LoadCursorW(None, cur) {
                        SetCursor(Some(c));
                    }
                }
                return LRESULT(1);
            }
        }
        WM_DESTROY => {
            STATE.with(|s| {
                let _ = s.borrow_mut().take();
            });
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--service") {
        let _ = service::run_service_dispatcher();
        return;
    }
    if args.iter().any(|a| a == "--host-agent") {
        host::run_headless_agent();
        return;
    }
    if args.iter().any(|a| a == "--install-service") {
        if let Ok(exe) = std::env::current_exe() {
            let _ = service::install_and_start_service(&exe);
            let _ = netcheck::allow_in_firewall();
        }
        return;
    }
    if args.iter().any(|a| a == "--uninstall-service") {
        let _ = service::uninstall_service();
        return;
    }

    let allow_multi = std::env::var("LEVPCTR_MULTI").ok().as_deref() == Some("1");
    let _single_mutex = if !allow_multi {
        unsafe {
            let m = CreateMutexW(None, false, w!(r"Local\LevPCTR.SingleInstance"));
            if GetLastError() == ERROR_ALREADY_EXISTS {
                if let Ok(existing) = FindWindowW(w!("LevPCTRWindow"), None) {
                    let _ = PostMessageW(Some(existing), WM_SHOW_SELF, WPARAM(0), LPARAM(0));
                }
                return;
            }
            m.ok()
        }
    } else {
        None
    };

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    gfx::startup();

    let hinst: HINSTANCE = unsafe { GetModuleHandleW(None).unwrap_or_default().into() };
    let cls = w!("LevPCTRWindow");
    let icon = unsafe { LoadIconW(Some(hinst), PCWSTR(1usize as *const u16)).ok() }.unwrap_or_default();
    let wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wndproc),
        hInstance: hinst,
        hIcon: icon,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
        lpszClassName: cls,
        ..Default::default()
    };
    unsafe { RegisterClassW(&wc) };

    let dpi = unsafe { GetDpiForSystem() as i32 }.max(96);
    let (ww, wh) = (WIN_W * dpi / 96, WIN_H * dpi / 96);
    let (sw, sh) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_APPWINDOW,
            cls,
            w!("LevPCTR"),
            WS_POPUP | WS_MINIMIZEBOX | WS_SYSMENU,
            (sw - ww) / 2,
            (sh - wh) / 2,
            ww,
            wh,
            None,
            None,
            Some(hinst),
            None,
        )
    }
    .expect("CreateWindowExW failed");

    unsafe {
        let pref = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, (&raw const pref).cast(), size_of_val(&pref) as u32);
        let dark = BOOL(1);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, (&raw const dark).cast(), size_of_val(&dark) as u32);
    }

    let dpi = unsafe { GetDpiForWindow(hwnd) as i32 }.max(96);
    let sc = |v: i32| v * dpi / 96;
    let (ui_tx, ui_rx) = mpsc::channel();
    let preview = std::env::var("LEVPCTR_PREVIEW").ok().as_deref() == Some("1");

    let mut cfg = Config::load();
    let (net_info, svc_state, hw_gpu) = if preview {
        cfg.host_password = String::from("X9K4M7P2");
        cfg.saved_peers = vec![
            levpctr_core::config::SavedPeer { name: String::from("Home RTX PC"), address: String::from("100.84.12.5:48210") },
            levpctr_core::config::SavedPeer { name: String::from("Studio PC"), address: String::from("192.168.1.40:48210") },
        ];
        (
            NetworkInfo {
                lan_ip: String::from("192.168.1.38"),
                mesh_ip: Some(String::from("100.84.12.5")),
                public_ip: Some(String::from("105.158.42.19")),
                upnp_mapped: true,
            },
            ServiceState::Running,
            Some(true),
        )
    } else {
        (
            NetworkInfo { lan_ip: net::local_lan_ip(), mesh_ip: None, public_ip: None, upnp_mapped: false },
            service::query_service_state(),
            None,
        )
    };

    let mut app = App {
        hwnd,
        dpi,
        cfg,
        net: net_info,
        addr_mode: if preview { AddrMode::Public } else { AddrMode::Lan },
        svc_state,
        hw_gpu,
        host_server: None,
        host_peer: None,
        host_err: None,
        show_host_pw: preview,
        copied_hint: None,
        remote_addr: if preview { String::from("105.158.42.19:48210") } else { String::new() },
        remote_pass: if preview { String::from("HOME1234") } else { String::new() },
        show_remote_pw: false,
        focus: FocusField::None,
        client_status: None,
        connecting: false,
        needs_fw: false,
        busy_action: false,
        ui_rx,
        ui_tx,
        hits: Vec::new(),
        hover: None,
        h2_f: Font::new(sc(16), 700, "Segoe UI"),
        bold_f: Font::new(sc(13), 600, "Segoe UI"),
        mono_f: Font::new(sc(13), 600, "Consolas"),
        small_f: Font::new(sc(11), 400, "Segoe UI"),
        badge_f: Font::new(sc(11), 700, "Segoe UI"),
        icon_f: Font::new(sc(11), 400, "Segoe MDL2 Assets"),
    };

    if !preview {
        app.start_local_host_if_needed();
        app.start_background_probes();
    }

    STATE.with(|s| *s.borrow_mut() = Some(app));

    let offscreen = std::env::var("LEVPCTR_OFFSCREEN").ok().as_deref() == Some("1");
    unsafe {
        if offscreen {
            let _ = MoveWindow(hwnd, -2600, -2600, ww, wh, true);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = UpdateWindow(hwnd);
        }
    }

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firewall_rule_command_validates_paths() {
        let cmd = netcheck::firewall_command(r"C:\Program Files\LevPCTR\LevPCTR.exe");
        assert!(cmd.is_some());
        assert!(cmd.unwrap().contains("LevPCTR"));
        assert!(netcheck::firewall_command(r"C:\bad&path\LevPCTR.exe").is_none());
    }
}
