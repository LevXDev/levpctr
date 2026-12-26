//! Ultra-Low-Latency Encrypted Client Controller + Interactive 1080p 60 FPS Remote Desktop Viewer.
use crate::audio::AudioPlayer;
use crate::codec::{DecodedFrame, H264Decoder};
use crate::config::DEFAULT_PORT;
use crate::crypto::{EncryptedStream, SessionPrefs, client_handshake};
use crate::input;
use crate::protocol::Message;
use std::ffi::c_void;
use std::io::Write;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

const WM_FRAME_READY: u32 = WM_APP + 20;
const TIMER_PING: usize = 10;
const TOP_BAR_H: i32 = 36;

#[derive(Debug, Clone)]
pub enum ClientEvent {
    Connecting(String),
    Connected { host_name: String, uac_ready: bool, hw_encoder: bool },
    Disconnected(Option<String>),
}

pub fn normalize_address(raw: &str) -> String {
    let t = raw.trim();
    if t.contains(':') { t.to_owned() } else { format!("{t}:{DEFAULT_PORT}") }
}

/// Connects to a LevPCTR Host PC over LAN, Tailscale Mesh, or Public IP (UPnP) and opens the
/// full-control 1080p @ 60 FPS encrypted viewer window on a dedicated thread.
pub fn connect_and_open_viewer<F>(address: String, password: String, prefs: SessionPrefs, on_event: F)
where
    F: Fn(ClientEvent) + Send + 'static,
{
    let target = normalize_address(&address);
    std::thread::Builder::new()
        .name(String::from("levpctr-client"))
        .spawn(move || {
            on_event(ClientEvent::Connecting(target.clone()));
            let Ok(mut addrs) = target.to_socket_addrs() else {
                on_event(ClientEvent::Disconnected(Some(format!("Invalid address: {target}"))));
                return;
            };
            let Some(sock_addr) = addrs.next() else {
                on_event(ClientEvent::Disconnected(Some(format!("Could not resolve: {target}"))));
                return;
            };
            let mut stream = match TcpStream::connect_timeout(&sock_addr, Duration::from_secs(6)) {
                Ok(s) => s,
                Err(e) => {
                    on_event(ClientEvent::Disconnected(Some(format!("Connection failed: {e}"))));
                    return;
                }
            };
            let _ = stream.set_nodelay(true);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(6)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(4)));

            let enc = match client_handshake(&mut stream, &password, prefs) {
                Ok(e) => e,
                Err(e) => {
                    on_event(ClientEvent::Disconnected(Some(e.to_string())));
                    return;
                }
            };
            let Ok(read_sock) = stream.try_clone() else {
                on_event(ClientEvent::Disconnected(Some(String::from("Socket clone failed"))));
                return;
            };
            let _ = read_sock.set_read_timeout(Some(Duration::from_millis(200)));

            let writer = Arc::new(Mutex::new((stream, enc)));
            let alive = Arc::new(AtomicBool::new(true));
            let latest_frame: Arc<Mutex<Option<DecodedFrame>>> = Arc::new(Mutex::new(None));
            let hwnd_slot = Arc::new(Mutex::new(0isize));
            let rtt_ms = Arc::new(AtomicU32::new(0));
            let live_fps = Arc::new(AtomicU32::new(0));
            let host_meta = Arc::new(Mutex::new((target.clone(), false, false)));

            // Start audio renderer if requested
            let audio = if prefs.audio { Some(AudioPlayer::start()) } else { None };

            // Spawn background receiver/decoder thread
            let rx_writer = Arc::clone(&writer);
            let rx_alive = Arc::clone(&alive);
            let rx_frame = Arc::clone(&latest_frame);
            let rx_hwnd = Arc::clone(&hwnd_slot);
            let rx_rtt = Arc::clone(&rtt_ms);
            let rx_fps = Arc::clone(&live_fps);
            let rx_meta = Arc::clone(&host_meta);
            let session_epoch = Instant::now();
            let mut r_sock = read_sock;

            let dec_thread = std::thread::Builder::new()
                .name(String::from("levpctr-decode"))
                .spawn(move || {
                    let mut decoder = H264Decoder::new(1920, 1080).ok();
                    let mut frames_sec = 0u32;
                    let mut fps_tick = Instant::now();

                    while rx_alive.load(Ordering::Acquire) {
                        let mut len_buf = [0u8; 4];
                        let plain = match std::io::Read::read_exact(&mut r_sock, &mut len_buf) {
                            Ok(()) => {
                                let len = u32::from_be_bytes(len_buf) as usize;
                                if !(16..=crate::crypto::MAX_RECORD_BYTES).contains(&len) {
                                    break;
                                }
                                let mut ct = vec![0u8; len];
                                if std::io::Read::read_exact(&mut r_sock, &mut ct).is_err() {
                                    break;
                                }
                                let mut full = Vec::with_capacity(4 + len);
                                full.extend_from_slice(&len_buf);
                                full.extend_from_slice(&ct);
                                let mut cur = std::io::Cursor::new(full);
                                let Ok(mut guard) = rx_writer.lock() else { break };
                                match guard.1.read_encrypted(&mut cur) {
                                    Ok(p) => p,
                                    Err(_) => break,
                                }
                            }
                            Err(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => {
                                continue;
                            }
                            Err(_) => break,
                        };

                        if let Some(msg) = Message::decode(&plain) {
                            match msg {
                                Message::HostInfo { uac_ready, hw_encoder, name, .. } => {
                                    if let Ok(mut m) = rx_meta.lock() {
                                        *m = (name.clone(), uac_ready, hw_encoder);
                                    }
                                    on_event(ClientEvent::Connected { host_name: name, uac_ready, hw_encoder });
                                }
                                Message::VideoH264 { ts_us, data, .. } => {
                                    if let Some(dec) = decoder.as_mut()
                                        && let Ok(decoded) = dec.decode(&data, ts_us)
                                    {
                                        if let Some(last) = decoded.into_iter().last() {
                                            frames_sec += 1;
                                            if let Ok(mut slot) = rx_frame.lock() {
                                                *slot = Some(last);
                                            }
                                            if let Ok(raw) = rx_hwnd.lock()
                                                && *raw != 0
                                            {
                                                unsafe {
                                                    let _ = PostMessageW(
                                                        Some(HWND(*raw as *mut c_void)),
                                                        WM_FRAME_READY,
                                                        WPARAM(0),
                                                        LPARAM(0),
                                                    );
                                                }
                                            }
                                        }
                                    }
                                    if fps_tick.elapsed() >= Duration::from_secs(1) {
                                        rx_fps.store(frames_sec, Ordering::Relaxed);
                                        frames_sec = 0;
                                        fps_tick = Instant::now();
                                    }
                                }
                                Message::AudioPcm { pcm, .. } => {
                                    if let Some(player) = &audio {
                                        player.push_pcm(pcm);
                                    }
                                }
                                Message::Pong(sent_us) => {
                                    let now_us = session_epoch.elapsed().as_micros() as u64;
                                    let ms = (now_us.saturating_sub(sent_us) / 1000) as u32;
                                    rx_rtt.store(ms, Ordering::Relaxed);
                                }
                                Message::Clipboard(txt) => {
                                    input::set_clipboard_text(&txt);
                                }
                                _ => {}
                            }
                        }
                    }
                    rx_alive.store(false, Ordering::Release);
                    if let Ok(raw) = rx_hwnd.lock()
                        && *raw != 0
                    {
                        unsafe {
                            let _ = PostMessageW(Some(HWND(*raw as *mut c_void)), WM_CLOSE, WPARAM(0), LPARAM(0));
                        }
                    }
                    on_event(ClientEvent::Disconnected(None));
                })
                .ok();

            // Run the interactive Win32 Remote Control Viewer Window on this thread
            run_viewer_window(
                target,
                Arc::clone(&writer),
                Arc::clone(&alive),
                latest_frame,
                hwnd_slot,
                rtt_ms,
                live_fps,
                host_meta,
                session_epoch,
            );

            alive.store(false, Ordering::Release);
            if let Some(t) = dec_thread {
                let _ = t.join();
            }
        })
        .ok();
}

fn send_client_msg(writer: &Arc<Mutex<(TcpStream, EncryptedStream)>>, msg: &Message) {
    let encoded = msg.encode();
    if let Ok(mut guard) = writer.lock() {
        let (stream, enc) = &mut *guard;
        let _ = enc.write_encrypted(stream, &encoded);
        let _ = stream.flush();
    }
}

struct ViewerState {
    writer: Arc<Mutex<(TcpStream, EncryptedStream)>>,
    alive: Arc<AtomicBool>,
    latest_frame: Arc<Mutex<Option<DecodedFrame>>>,
    rtt_ms: Arc<AtomicU32>,
    live_fps: Arc<AtomicU32>,
    host_meta: Arc<Mutex<(String, bool, bool)>>,
    epoch: Instant,
    video_rect: RECT,
    fullscreen: bool,
    saved_rect: RECT,
    saved_style: i32,
    btn_cad: RECT,
    btn_clip: RECT,
    btn_fs: RECT,
    btn_disc: RECT,
    ui_font: HFONT,
}

#[allow(clippy::too_many_arguments)]
fn run_viewer_window(
    title: String,
    writer: Arc<Mutex<(TcpStream, EncryptedStream)>>,
    alive: Arc<AtomicBool>,
    latest_frame: Arc<Mutex<Option<DecodedFrame>>>,
    hwnd_slot: Arc<Mutex<isize>>,
    rtt_ms: Arc<AtomicU32>,
    live_fps: Arc<AtomicU32>,
    host_meta: Arc<Mutex<(String, bool, bool)>>,
    epoch: Instant,
) {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let cls = w!("LevPCTRViewerWindow");
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(viewer_wndproc),
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: CreateSolidBrush(COLORREF(0x0009_0b10)),
            lpszClassName: cls,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let sw = GetSystemMetrics(SM_CXSCREEN);
        let sh = GetSystemMetrics(SM_CYSCREEN);
        let ww = ((sw as f32) * 0.80).round() as i32;
        let wh = ((sh as f32) * 0.80).round() as i32;

        let mut lf = LOGFONTW { lfHeight: -13, lfWeight: 600, lfQuality: CLEARTYPE_QUALITY, ..Default::default() };
        for (d, s) in lf.lfFaceName.iter_mut().zip("Segoe UI".encode_utf16()) {
            *d = s;
        }
        let ui_font = CreateFontIndirectW(&lf);

        let state = Box::new(ViewerState {
            writer,
            alive,
            latest_frame,
            rtt_ms,
            live_fps,
            host_meta,
            epoch,
            video_rect: RECT { left: 0, top: TOP_BAR_H, right: ww, bottom: wh },
            fullscreen: false,
            saved_rect: RECT::default(),
            saved_style: 0,
            btn_cad: RECT::default(),
            btn_clip: RECT::default(),
            btn_fs: RECT::default(),
            btn_disc: RECT::default(),
            ui_font,
        });
        let ptr = Box::into_raw(state);
        let wide_title = HSTRING::from(format!("LevPCTR — {title} (1080p 60fps E2E)"));

        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            cls,
            PCWSTR(wide_title.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            (sw - ww) / 2,
            (sh - wh) / 2,
            ww,
            wh,
            None,
            None,
            Some(hinst),
            Some(ptr.cast()),
        ) else {
            let _ = Box::from_raw(ptr);
            return;
        };

        if let Ok(mut slot) = hwnd_slot.lock() {
            *slot = hwnd.0 as isize;
        }
        let _ = SetTimer(Some(hwnd), TIMER_PING, 1500, None);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = UpdateWindow(hwnd);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if let Ok(mut slot) = hwnd_slot.lock() {
            *slot = 0;
        }
    }
}

fn map_to_norm(st: &ViewerState, x: i32, y: i32) -> Option<(u16, u16)> {
    let r = st.video_rect;
    let vw = (r.right - r.left).max(1);
    let vh = (r.bottom - r.top).max(1);
    if y < r.top {
        return None;
    }
    let nx = (((x - r.left).clamp(0, vw) as f64 / vw as f64) * 65535.0).round() as u16;
    let ny = (((y - r.top).clamp(0, vh) as f64 / vh as f64) * 65535.0).round() as u16;
    Some((nx, ny))
}

fn pt_in(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

unsafe extern "system" fn viewer_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            let cs = &*(lp.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ViewerState;
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let st = &mut *ptr;

        match msg {
            WM_ERASEBKGND => return LRESULT(1),
            WM_FRAME_READY => {
                let _ = InvalidateRect(Some(hwnd), None, false);
                return LRESULT(0);
            }
            WM_TIMER if wp.0 == TIMER_PING => {
                let us = st.epoch.elapsed().as_micros() as u64;
                send_client_msg(&st.writer, &Message::Ping(us));
                let _ = InvalidateRect(Some(hwnd), Some(&RECT { left: 0, top: 0, right: 4000, bottom: TOP_BAR_H }), false);
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                let (x, y) = ((lp.0 & 0xffff) as i16 as i32, ((lp.0 >> 16) & 0xffff) as i16 as i32);
                if let Some((nx, ny)) = map_to_norm(st, x, y) {
                    send_client_msg(&st.writer, &Message::MouseMove { norm_x: nx, norm_y: ny });
                }
                return LRESULT(0);
            }
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONUP => {
                let (x, y) = ((lp.0 & 0xffff) as i16 as i32, ((lp.0 >> 16) & 0xffff) as i16 as i32);
                if msg == WM_LBUTTONUP && y < TOP_BAR_H {
                    if pt_in(&st.btn_cad, x, y) {
                        send_client_msg(&st.writer, &Message::SendSas);
                    } else if pt_in(&st.btn_clip, x, y) {
                        if let Some(txt) = input::get_clipboard_text() {
                            send_client_msg(&st.writer, &Message::Clipboard(txt));
                        }
                    } else if pt_in(&st.btn_fs, x, y) {
                        toggle_fullscreen(hwnd, st);
                    } else if pt_in(&st.btn_disc, x, y) {
                        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                    return LRESULT(0);
                }
                if let Some((nx, ny)) = map_to_norm(st, x, y) {
                    let (btn, down) = match msg {
                        WM_LBUTTONDOWN => (0, true),
                        WM_LBUTTONUP => (0, false),
                        WM_RBUTTONDOWN => (1, true),
                        WM_RBUTTONUP => (1, false),
                        WM_MBUTTONDOWN => (2, true),
                        _ => (2, false),
                    };
                    send_client_msg(&st.writer, &Message::MouseButton { button: btn, down, norm_x: nx, norm_y: ny });
                }
                return LRESULT(0);
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xffff) as i16;
                send_client_msg(&st.writer, &Message::MouseWheel { delta_y: delta, delta_x: 0 });
                return LRESULT(0);
            }
            WM_MOUSEHWHEEL => {
                let delta = ((wp.0 >> 16) & 0xffff) as i16;
                send_client_msg(&st.writer, &Message::MouseWheel { delta_y: 0, delta_x: delta });
                return LRESULT(0);
            }
            WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => {
                let down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
                let vk = wp.0 as u32;
                if down && vk == 0x7A {
                    // F11 toggles viewer fullscreen locally
                    toggle_fullscreen(hwnd, st);
                    return LRESULT(0);
                }
                let scancode = ((lp.0 >> 16) & 0xff) as u16;
                let extended = ((lp.0 >> 24) & 1) != 0;
                if scancode != 0 {
                    send_client_msg(&st.writer, &Message::KeyEvent { scancode, extended, down });
                }
                return LRESULT(0);
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let mut cr = RECT::default();
                let _ = GetClientRect(hwnd, &mut cr);
                let (cw, ch) = ((cr.right - cr.left).max(1), (cr.bottom - cr.top).max(1));

                // Sleek Top Control & Telemetry Bar
                let bar_bg = CreateSolidBrush(COLORREF(0x001a_130f)); // #0f131a BGR
                FillRect(dc, &RECT { left: 0, top: 0, right: cw, bottom: TOP_BAR_H }, bar_bg);
                let _ = DeleteObject(bar_bg.into());

                let (hname, uac_ok, hw_ok) = st.host_meta.lock().map(|g| g.clone()).unwrap_or_default();
                let rtt = st.rtt_ms.load(Ordering::Relaxed);
                let fps = st.live_fps.load(Ordering::Relaxed);
                let enc_lbl = if hw_ok { "GPU" } else { "CPU" };
                let uac_lbl = if uac_ok { "UAC Ready" } else { "Standard" };
                let telemetry = format!("● {hname}   ·   {fps} FPS   ·   {rtt} ms   ·   {enc_lbl}   ·   {uac_lbl}   ·   E2E");

                SelectObject(dc, st.ui_font.into());
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(dc, COLORREF(0x00fa_f2f0));
                let mut tr = RECT { left: 12, top: 0, right: cw - 360, bottom: TOP_BAR_H };
                let mut tbuf: Vec<u16> = telemetry.encode_utf16().collect();
                DrawTextW(dc, &mut tbuf, &mut tr, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);

                st.btn_disc = RECT { left: cw - 92, top: 5, right: cw - 8, bottom: TOP_BAR_H - 5 };
                st.btn_fs = RECT { left: st.btn_disc.left - 86, top: 5, right: st.btn_disc.left - 6, bottom: TOP_BAR_H - 5 };
                st.btn_clip = RECT { left: st.btn_fs.left - 82, top: 5, right: st.btn_fs.left - 6, bottom: TOP_BAR_H - 5 };
                st.btn_cad = RECT { left: st.btn_clip.left - 96, top: 5, right: st.btn_clip.left - 6, bottom: TOP_BAR_H - 5 };

                draw_bar_btn(dc, &st.btn_cad, "Ctrl+Alt+Del", 0x0038_281e, 0x00fc_d3a5);
                draw_bar_btn(dc, &st.btn_clip, "Clipboard", 0x0038_281e, 0x00fa_f2f0);
                draw_bar_btn(dc, &st.btn_fs, if st.fullscreen { "Window" } else { "Full (F11)" }, 0x0038_281e, 0x00fa_f2f0);
                draw_bar_btn(dc, &st.btn_disc, "Disconnect", 0x0044_249e, 0x00ff_ffff);

                // Video Canvas
                let vid_area = RECT { left: 0, top: TOP_BAR_H, right: cw, bottom: ch };
                let black = CreateSolidBrush(COLORREF(0x0000_0000));
                if let Ok(guard) = st.latest_frame.lock()
                    && let Some(frame) = guard.as_ref()
                {
                    let avail_w = (vid_area.right - vid_area.left).max(1);
                    let avail_h = (vid_area.bottom - vid_area.top).max(1);
                    let scale = (avail_w as f32 / frame.width as f32).min(avail_h as f32 / frame.height as f32);
                    let dw = ((frame.width as f32) * scale).round() as i32;
                    let dh = ((frame.height as f32) * scale).round() as i32;
                    let dx = (avail_w - dw) / 2;
                    let dy = TOP_BAR_H + (avail_h - dh) / 2;
                    st.video_rect = RECT { left: dx, top: dy, right: dx + dw, bottom: dy + dh };

                    if dx > 0 {
                        FillRect(dc, &RECT { left: 0, top: TOP_BAR_H, right: dx, bottom: ch }, black);
                        FillRect(dc, &RECT { left: dx + dw, top: TOP_BAR_H, right: cw, bottom: ch }, black);
                    }
                    if dy > TOP_BAR_H {
                        FillRect(dc, &RECT { left: 0, top: TOP_BAR_H, right: cw, bottom: dy }, black);
                        FillRect(dc, &RECT { left: 0, top: dy + dh, right: cw, bottom: ch }, black);
                    }

                    let bmi = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: frame.width as i32,
                            biHeight: -(frame.height as i32),
                            biPlanes: 1,
                            biBitCount: 32,
                            biCompression: BI_RGB.0,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    let _ = SetStretchBltMode(dc, HALFTONE);
                    let _ = StretchDIBits(
                        dc,
                        dx,
                        dy,
                        dw,
                        dh,
                        0,
                        0,
                        frame.width as i32,
                        frame.height as i32,
                        Some(frame.bgra.as_ptr().cast()),
                        &bmi,
                        DIB_RGB_COLORS,
                        SRCCOPY,
                    );
                } else {
                    FillRect(dc, &vid_area, black);
                    SetTextColor(dc, COLORREF(0x00b8_a394));
                    let mut wait_r = vid_area;
                    let mut wbuf: Vec<u16> = "Establishing 1080p 60 FPS encrypted stream...".encode_utf16().collect();
                    DrawTextW(dc, &mut wbuf, &mut wait_r, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                }
                let _ = DeleteObject(black.into());
                let _ = EndPaint(hwnd, &ps);
                return LRESULT(0);
            }
            WM_DESTROY => {
                let _ = KillTimer(Some(hwnd), TIMER_PING);
                st.alive.store(false, Ordering::Release);
                let _ = DeleteObject(st.ui_font.into());
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = Box::from_raw(ptr);
                PostQuitMessage(0);
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

unsafe fn draw_bar_btn(dc: HDC, r: &RECT, label: &str, bg_bgr: u32, fg_bgr: u32) {
    unsafe {
        let b = CreateSolidBrush(COLORREF(bg_bgr));
        FillRect(dc, r, b);
        let _ = DeleteObject(b.into());
        SetTextColor(dc, COLORREF(fg_bgr));
        let mut rr = *r;
        let mut buf: Vec<u16> = label.encode_utf16().collect();
        DrawTextW(dc, &mut buf, &mut rr, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }
}

unsafe fn toggle_fullscreen(hwnd: HWND, st: &mut ViewerState) {
    unsafe {
        if !st.fullscreen {
            let _ = GetWindowRect(hwnd, &mut st.saved_rect);
            st.saved_style = GetWindowLongW(hwnd, GWL_STYLE);
            let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(mon, &mut mi);
            SetWindowLongW(hwnd, GWL_STYLE, (WS_POPUP | WS_VISIBLE).0 as i32);
            let r = mi.rcMonitor;
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOP),
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_FRAMECHANGED | SWP_SHOWWINDOW,
            );
            st.fullscreen = true;
        } else {
            SetWindowLongW(hwnd, GWL_STYLE, st.saved_style);
            let r = st.saved_rect;
            let _ = SetWindowPos(
                hwnd,
                None,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_FRAMECHANGED | SWP_SHOWWINDOW,
            );
            st.fullscreen = false;
        }
    }
}
