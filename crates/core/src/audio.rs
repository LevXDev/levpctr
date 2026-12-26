//! Low-latency Windows WASAPI Loopback Capture (Host) & WASAPI PCM Renderer (Client).
use std::ptr::copy_nonoverlapping;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::thread::JoinHandle;
use std::time::Duration;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};

pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: u16 = 2;
pub const BITS_PER_SAMPLE: u16 = 16;

fn pcm_format() -> WAVEFORMATEX {
    let block_align = CHANNELS * (BITS_PER_SAMPLE / 8);
    WAVEFORMATEX {
        wFormatTag: 1, // WAVE_FORMAT_PCM
        nChannels: CHANNELS,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * u32::from(block_align),
        nBlockAlign: block_align,
        wBitsPerSample: BITS_PER_SAMPLE,
        cbSize: 0,
    }
}

/// Captures system desktop audio on Host PC via WASAPI Loopback (`48 kHz, 16-bit stereo`).
pub struct AudioCapturer {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl AudioCapturer {
    pub fn start<F>(on_chunk: F) -> Self
    where
        F: Fn(Vec<u8>) + Send + 'static,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name(String::from("levpctr-audio-cap"))
            .spawn(move || {
                let _ = run_loopback(stop_flag, on_chunk);
            })
            .ok();
        Self { stop, thread }
    }
}

impl Drop for AudioCapturer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run_loopback<F: Fn(Vec<u8>)>(stop: Arc<AtomicBool>, on_chunk: F) -> Result<(), String> {
    unsafe {
        let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let res = run_loopback_inner(stop, on_chunk);
        if com {
            CoUninitialize();
        }
        res
    }
}

unsafe fn run_loopback_inner<F: Fn(Vec<u8>)>(stop: Arc<AtomicBool>, on_chunk: F) -> Result<(), String> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| e.to_string())?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).map_err(|e| e.to_string())?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(|e| e.to_string())?;
        let fmt = pcm_format();
        let frame_bytes = usize::from(fmt.nBlockAlign);
        let flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 400_000, 0, &fmt, None).map_err(|e| e.to_string())?;
        let capture: IAudioCaptureClient = client.GetService().map_err(|e| e.to_string())?;
        client.Start().map_err(|e| e.to_string())?;

        while !stop.load(Ordering::Acquire) {
            let mut pkt_len = capture.GetNextPacketSize().unwrap_or(0);
            if pkt_len == 0 {
                std::thread::sleep(Duration::from_millis(6));
                continue;
            }
            while pkt_len > 0 && !stop.load(Ordering::Acquire) {
                let mut data = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut cflags = 0u32;
                if capture.GetBuffer(&mut data, &mut frames, &mut cflags, None, None).is_ok() {
                    let bytes = (frames as usize) * frame_bytes;
                    if bytes > 0 {
                        let silent = (cflags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0;
                        if !silent && !data.is_null() {
                            let slice = std::slice::from_raw_parts(data, bytes);
                            on_chunk(slice.to_vec());
                        }
                    }
                    let _ = capture.ReleaseBuffer(frames);
                }
                pkt_len = capture.GetNextPacketSize().unwrap_or(0);
            }
        }
        let _ = client.Stop();
        Ok(())
    }
}

/// Low-latency WASAPI PCM renderer on the Client PC.
pub struct AudioPlayer {
    tx: Option<SyncSender<Vec<u8>>>,
    thread: Option<JoinHandle<()>>,
}

impl AudioPlayer {
    pub fn start() -> Self {
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(16);
        let thread = std::thread::Builder::new()
            .name(String::from("levpctr-audio-play"))
            .spawn(move || {
                let _ = run_player(rx);
            })
            .ok();
        Self { tx: Some(tx), thread }
    }

    pub fn push_pcm(&self, chunk: Vec<u8>) {
        if let Some(tx) = &self.tx
            && let Err(TrySendError::Full(_)) = tx.try_send(chunk)
        {
            // Never accumulate audio lag
        }
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run_player(rx: mpsc::Receiver<Vec<u8>>) -> Result<(), String> {
    unsafe {
        let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let res = run_player_inner(rx);
        if com {
            CoUninitialize();
        }
        res
    }
}

unsafe fn run_player_inner(rx: mpsc::Receiver<Vec<u8>>) -> Result<(), String> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| e.to_string())?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).map_err(|e| e.to_string())?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(|e| e.to_string())?;
        let fmt = pcm_format();
        let frame_bytes = usize::from(fmt.nBlockAlign);
        let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 600_000, 0, &fmt, None).map_err(|e| e.to_string())?;
        let buf_frames = client.GetBufferSize().map_err(|e| e.to_string())?;
        let render: IAudioRenderClient = client.GetService().map_err(|e| e.to_string())?;
        client.Start().map_err(|e| e.to_string())?;

        let mut pending = Vec::new();
        while let Ok(chunk) = rx.recv() {
            pending.extend_from_slice(&chunk);
            let max_bytes = (SAMPLE_RATE as usize * frame_bytes * 70) / 1000;
            if pending.len() > max_bytes {
                let drop_n = ((pending.len() - max_bytes) / frame_bytes) * frame_bytes;
                pending.drain(..drop_n);
            }
            while pending.len() >= frame_bytes {
                let pad = client.GetCurrentPadding().unwrap_or(buf_frames);
                let avail = buf_frames.saturating_sub(pad) as usize;
                if avail == 0 {
                    std::thread::sleep(Duration::from_millis(3));
                    continue;
                }
                let want = (pending.len() / frame_bytes).min(avail);
                if want == 0 {
                    break;
                }
                if let Ok(dst) = render.GetBuffer(want as u32) {
                    let bytes = want * frame_bytes;
                    copy_nonoverlapping(pending.as_ptr(), dst, bytes);
                    let _ = render.ReleaseBuffer(want as u32, 0);
                    pending.drain(..bytes);
                } else {
                    break;
                }
            }
        }
        let _ = client.Stop();
        Ok(())
    }
}
