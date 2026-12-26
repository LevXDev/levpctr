//! Ultra-Low-Latency Encrypted Host Engine (DXGI/UAC Capture + GPU H.264 + WASAPI Loopback + Full Input).
use crate::audio::AudioCapturer;
use crate::capture::ScreenCapturer;
use crate::codec::H264Encoder;
use crate::config::Config;
use crate::crypto::{EncryptedStream, SessionPrefs, host_handshake};
use crate::input;
use crate::protocol::{Message, VIDEO_FLAG_KEYFRAME};
use crate::service::is_running_as_system;
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub enum HostEvent {
    Listening { port: u16, uac_ready: bool },
    ClientConnected { peer: String },
    ClientDisconnected,
    Error(String),
}

pub struct HostServer {
    stop: Arc<AtomicBool>,
    password: Arc<Mutex<String>>,
    thread: Option<JoinHandle<()>>,
}

impl HostServer {
    pub fn start<F>(port: u16, initial_password: String, on_event: F) -> Self
    where
        F: Fn(HostEvent) + Send + 'static,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let password = Arc::new(Mutex::new(initial_password));
        let pw_ref = Arc::clone(&password);

        let thread = std::thread::Builder::new()
            .name(String::from("levpctr-host"))
            .spawn(move || {
                let listener = match TcpListener::bind(("0.0.0.0", port)) {
                    Ok(l) => l,
                    Err(e) => {
                        on_event(HostEvent::Error(format!("Port {port} busy: {e}")));
                        return;
                    }
                };
                let actual_port = listener.local_addr().map(|a| a.port()).unwrap_or(port);
                let _ = listener.set_nonblocking(true);
                on_event(HostEvent::Listening { port: actual_port, uac_ready: is_running_as_system() });

                while !stop_flag.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, addr)) => {
                            let pw = pw_ref.lock().map(|g| g.clone()).unwrap_or_default();
                            // Also refresh from shared config so SYSTEM service always sees latest UI password
                            let effective_pw = if is_running_as_system() {
                                Config::load().host_password
                            } else {
                                pw
                            };
                            on_event(HostEvent::ClientConnected { peer: addr.ip().to_string() });
                            serve_session(stream, &effective_pw, &stop_flag);
                            on_event(HostEvent::ClientDisconnected);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        Err(_) => {
                            std::thread::sleep(Duration::from_millis(120));
                        }
                    }
                }
            })
            .ok();

        Self { stop, password, thread }
    }

    pub fn update_password(&self, new_pw: String) {
        if let Ok(mut g) = self.password.lock() {
            *g = new_pw;
        }
    }
}

impl Drop for HostServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Runs headless forever (used by `--host-agent` launched inside interactive session by `LevPCTRService`).
pub fn run_headless_agent() {
    let cfg = Config::load();
    let _server = HostServer::start(cfg.host_port, cfg.host_password, |_| {});
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

fn serve_session(mut stream: TcpStream, expected_password: &str, global_stop: &Arc<AtomicBool>) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(6)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(4)));

    let Ok((enc, prefs)) = host_handshake(&mut stream, expected_password) else {
        return;
    };
    let Ok(read_stream) = stream.try_clone() else {
        return;
    };
    let _ = read_stream.set_read_timeout(Some(Duration::from_millis(150)));

    let session_alive = Arc::new(AtomicBool::new(true));
    let idr_requested = Arc::new(AtomicBool::new(true));

    // Split encrypted state cleanly: reader owns rx_cipher? EncryptedStream holds both, so wrap send/recv separately
    // Instead, protect EncryptedStream's tx/rx via two separate channels or wrap writer!
    // Actually EncryptedStream has independent tx_cipher/tx_seq and rx_cipher/rx_seq, so let's keep a single
    // mutex ONLY around `tx` while reader uses a separate split, OR lock briefly on write (~0.02 ms)!
    let writer_stream = Arc::new(Mutex::new((stream, enc)));

    let mut capturer = ScreenCapturer::new();
    let (raw_w, raw_h) = capturer.dimensions();
    let (enc_w, enc_h) = fit_dimensions(raw_w, raw_h, prefs);
    let Ok(mut encoder) = H264Encoder::new(enc_w, enc_h, u32::from(prefs.fps), u32::from(prefs.bitrate_mbps)) else {
        return;
    };

    let pc_name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| String::from("Home-PC"));
    let info_msg = Message::HostInfo {
        width: enc_w as u16,
        height: enc_h as u16,
        uac_ready: is_running_as_system(),
        hw_encoder: encoder.is_hardware,
        name: pc_name,
    };
    if send_msg(&writer_stream, &info_msg).is_err() {
        return;
    }

    // Start WASAPI Loopback Audio Capture if requested
    let _audio = if prefs.audio {
        let w_aud = Arc::clone(&writer_stream);
        let alive_aud = Arc::clone(&session_alive);
        let start_t = Instant::now();
        Some(AudioCapturer::start(move |pcm| {
            if !alive_aud.load(Ordering::Acquire) {
                return;
            }
            let msg = Message::AudioPcm { ts_us: start_t.elapsed().as_micros() as u64, pcm };
            if send_msg(&w_aud, &msg).is_err() {
                alive_aud.store(false, Ordering::Release);
            }
        }))
    } else {
        None
    };

    // Reader thread: processes instant <1ms Mouse / Keyboard / Ctrl+Alt+Del / Clipboard / Ping
    let r_alive = Arc::clone(&session_alive);
    let r_global = Arc::clone(global_stop);
    let r_idr = Arc::clone(&idr_requested);
    let r_writer = Arc::clone(&writer_stream);
    let mut r_sock = read_stream;

    // Note: EncryptedStream holds rx_cipher too, so we read raw length+ciphertext from r_sock without locking,
    // and only briefly touch rx_cipher to decrypt — zero contention with video/audio writes!
    let reader_thread = std::thread::Builder::new()
        .name(String::from("levpctr-host-in"))
        .spawn(move || {
            while r_alive.load(Ordering::Acquire) && !r_global.load(Ordering::Acquire) {
                let plain = {
                    let mut len_buf = [0u8; 4];
                    match std::io::Read::read_exact(&mut r_sock, &mut len_buf) {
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
                            let Ok(mut guard) = r_writer.lock() else { break };
                            match guard.1.read_encrypted(&mut cur) {
                                Ok(p) => p,
                                Err(_) => break,
                            }
                        }
                        Err(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => {
                            continue;
                        }
                        Err(_) => break,
                    }
                };
                if let Some(msg) = Message::decode(&plain) {
                    match msg {
                        Message::MouseMove { norm_x, norm_y } => input::inject_mouse_move(norm_x, norm_y),
                        Message::MouseButton { button, down, norm_x, norm_y } => {
                            input::inject_mouse_button(button, down, norm_x, norm_y);
                        }
                        Message::MouseWheel { delta_y, delta_x } => input::inject_mouse_wheel(delta_y, delta_x),
                        Message::KeyEvent { scancode, extended, down } => input::inject_key(scancode, extended, down),
                        Message::Clipboard(txt) => input::set_clipboard_text(&txt),
                        Message::SendSas => input::send_ctrl_alt_del(),
                        Message::RequestIdr => r_idr.store(true, Ordering::Release),
                        Message::Ping(ts) => {
                            let _ = send_msg(&r_writer, &Message::Pong(ts));
                        }
                        _ => {}
                    }
                }
            }
            r_alive.store(false, Ordering::Release);
        })
        .ok();

    // High-precision 60/120 FPS capture & GPU encode loop
    let frame_interval = Duration::from_micros(1_000_000 / u64::from(prefs.fps.max(30)));
    let session_start = Instant::now();
    let mut last_sent = Instant::now() - Duration::from_secs(1);

    while session_alive.load(Ordering::Acquire) && !global_stop.load(Ordering::Acquire) {
        let loop_start = Instant::now();
        let need_idr = idr_requested.swap(false, Ordering::AcqRel);
        let heartbeat_frame = last_sent.elapsed() >= Duration::from_millis(500);

        if need_idr {
            encoder.force_keyframe();
        }

        if let Ok(Some(frame)) = capturer.grab(14, need_idr || heartbeat_frame) {
            if let Ok(packets) = encoder.encode_bgra(&frame.bgra, frame.width, frame.height) {
                for pkt in packets {
                    if pkt.data.is_empty() {
                        continue;
                    }
                    let msg = Message::VideoH264 {
                        flags: if pkt.keyframe { VIDEO_FLAG_KEYFRAME } else { 0 },
                        ts_us: session_start.elapsed().as_micros() as u64,
                        width: encoder.width as u16,
                        height: encoder.height as u16,
                        data: pkt.data,
                    };
                    if send_msg(&writer_stream, &msg).is_err() {
                        session_alive.store(false, Ordering::Release);
                        break;
                    }
                    last_sent = Instant::now();
                }
            }
        }

        let elapsed = loop_start.elapsed();
        if elapsed < frame_interval {
            std::thread::sleep(frame_interval - elapsed);
        }
    }

    session_alive.store(false, Ordering::Release);
    if let Some(t) = reader_thread {
        let _ = t.join();
    }
}

fn send_msg(shared: &Arc<Mutex<(TcpStream, EncryptedStream)>>, msg: &Message) -> std::io::Result<()> {
    let encoded = msg.encode();
    let mut guard = shared.lock().map_err(|_| std::io::Error::other("lock poisoned"))?;
    let (stream, enc) = &mut *guard;
    enc.write_encrypted(stream, &encoded)?;
    stream.flush()
}

fn fit_dimensions(raw_w: u32, raw_h: u32, prefs: SessionPrefs) -> (u32, u32) {
    let max_w = u32::from(prefs.max_width);
    let max_h = u32::from(prefs.max_height);
    if max_w == 0 || max_h == 0 || (raw_w <= max_w && raw_h <= max_h) {
        return ((raw_w & !1).max(64), (raw_h & !1).max(64));
    }
    let scale = (max_w as f64 / raw_w as f64).min(max_h as f64 / raw_h as f64);
    let w = (((raw_w as f64) * scale).round() as u32) & !1;
    let h = (((raw_h as f64) * scale).round() as u32) & !1;
    (w.max(64), h.max(64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_4k_monitor_cleanly_to_1080p() {
        let prefs = SessionPrefs::default();
        assert_eq!(fit_dimensions(3840, 2160, prefs), (1920, 1080));
        assert_eq!(fit_dimensions(2560, 1440, prefs), (1920, 1080));
        assert_eq!(fit_dimensions(1920, 1080, prefs), (1920, 1080));
        let native = SessionPrefs { max_width: 0, max_height: 0, ..prefs };
        assert_eq!(fit_dimensions(2560, 1440, native), (2560, 1440));
    }
}
