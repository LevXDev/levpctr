//! Ultra-Low-Latency Windows Media Foundation GPU H.264 Encoder (NVENC/QSV/AMF + SW fallback)
//! and Hardware/Low-Latency H.264 Decoder + single-pass BGRA<->NV12 scaler.
use std::ptr::copy_nonoverlapping;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, Interface};

// Microsoft H.264 Video Decoder MFT ({62CE7E72-4C71-4D20-B15D-452831A87D9D})
const CLSID_H264_DECODER_MFT: GUID = GUID::from_u128(0x62ce7e72_4c71_4d20_b15d_452831a87d9d);
// Microsoft H.264 Video Encoder MFT ({6CA50344-051A-4DED-9779-A43305165E35})
const CLSID_H264_ENCODER_MFT: GUID = GUID::from_u128(0x6ca50344_051a_4ded_9779_a43305165e35);

pub struct EncodedPacket {
    pub keyframe: bool,
    pub data: Vec<u8>,
}

pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

struct MfGuard {
    com_ok: bool,
    mf_ok: bool,
}

impl Drop for MfGuard {
    fn drop(&mut self) {
        unsafe {
            if self.mf_ok {
                let _ = MFShutdown();
            }
            if self.com_ok {
                CoUninitialize();
            }
        }
    }
}

pub struct H264Encoder {
    mft: IMFTransform,
    event_gen: Option<IMFMediaEventGenerator>,
    codec_api: Option<ICodecAPI>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub is_hardware: bool,
    nv12_buf: Vec<u8>,
    frame_idx: u64,
    // Declared LAST so COM/MF interfaces above release BEFORE MFShutdown/CoUninitialize.
    _mf: MfGuard,
}

impl H264Encoder {
    pub fn new(width: u32, height: u32, fps: u32, bitrate_mbps: u32) -> Result<Self, String> {
        let w = (width & !1).max(64);
        let h = (height & !1).max(64);
        let fps = fps.clamp(30, 120);
        let bitrate = bitrate_mbps.clamp(2, 35) * 1_000_000;

        unsafe {
            let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            let mf_ok = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).is_ok();
            if !mf_ok {
                if com_ok {
                    CoUninitialize();
                }
                return Err(String::from("MFStartup failed"));
            }

            // Try real GPU Hardware H.264 encoder first (NVENC / QuickSync / AMF)
            if let Ok(enc) = Self::try_create_hardware(w, h, fps, bitrate, com_ok, mf_ok) {
                return Ok(enc);
            }
            // Seamless fallback to Microsoft low-latency software H.264 MFT
            match Self::try_create_software(w, h, fps, bitrate, com_ok, mf_ok) {
                Ok(enc) => Ok(enc),
                Err(e) => {
                    let _ = MFShutdown();
                    if com_ok {
                        CoUninitialize();
                    }
                    Err(e)
                }
            }
        }
    }

    unsafe fn try_create_hardware(
        w: u32,
        h: u32,
        fps: u32,
        bitrate: u32,
        com_ok: bool,
        mf_ok: bool,
    ) -> Result<Self, String> {
        unsafe {
            let out_reg = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
            let mut ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0u32;
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                None,
                Some(&out_reg),
                &mut ptr,
                &mut count,
            )
            .map_err(|e| e.to_string())?;

            if ptr.is_null() || count == 0 {
                return Err(String::from("No hardware H.264 encoder"));
            }
            let slice = std::slice::from_raw_parts_mut(ptr, count as usize);
            let mut result = Err(String::from("Hardware H.264 activation failed"));
            for slot in slice.iter_mut() {
                if let Some(act) = slot.take()
                    && result.is_err()
                    && let Ok(mft) = act.ActivateObject::<IMFTransform>()
                {
                    if let Ok(enc) = Self::configure_mft(mft, w, h, fps, bitrate, true, com_ok, mf_ok) {
                        result = Ok(enc);
                    }
                }
            }
            CoTaskMemFree(Some(ptr.cast()));
            result
        }
    }

    unsafe fn try_create_software(
        w: u32,
        h: u32,
        fps: u32,
        bitrate: u32,
        com_ok: bool,
        mf_ok: bool,
    ) -> Result<Self, String> {
        unsafe {
            let mft: IMFTransform = CoCreateInstance(&CLSID_H264_ENCODER_MFT, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("Software H.264 encoder unavailable: {e}"))?;
            Self::configure_mft(mft, w, h, fps, bitrate, false, com_ok, mf_ok)
        }
    }

    unsafe fn configure_mft(
        mft: IMFTransform,
        w: u32,
        h: u32,
        fps: u32,
        bitrate: u32,
        is_hardware: bool,
        com_ok: bool,
        mf_ok: bool,
    ) -> Result<Self, String> {
        unsafe {
            let mut is_async = false;
            if let Ok(attrs) = mft.GetAttributes() {
                if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                    let _ = attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
                    is_async = true;
                }
                let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            }

            let codec_api: Option<ICodecAPI> = mft.cast().ok();
            if let Some(api) = &codec_api {
                let v_true = VARIANT::from(true);
                let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &v_true);
                let v_rate = VARIANT::from(eAVEncCommonRateControlMode_LowDelayVBR.0 as u32);
                let _ = api.SetValue(&CODECAPI_AVEncCommonRateControlMode, &v_rate);
                let v_bps = VARIANT::from(bitrate);
                let _ = api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &v_bps);
                let v_gop = VARIANT::from(fps * 2);
                let _ = api.SetValue(&CODECAPI_AVEncMPVGOPSize, &v_gop);
                let v_speed = VARIANT::from(0u32);
                let _ = api.SetValue(&CODECAPI_AVEncCommonQualityVsSpeed, &v_speed);
            }

            let packed_size = (u64::from(w) << 32) | u64::from(h);
            let packed_fps = (u64::from(fps) << 32) | 1u64;
            let packed_par = (1u64 << 32) | 1u64;

            // Output type (H.264) MUST be set before input type
            let out_t = MFCreateMediaType().map_err(|e| e.to_string())?;
            out_t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| e.to_string())?;
            out_t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).map_err(|e| e.to_string())?;
            out_t.SetUINT32(&MF_MT_AVG_BITRATE, bitrate).map_err(|e| e.to_string())?;
            out_t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(|e| e.to_string())?;
            out_t.SetUINT64(&MF_MT_FRAME_SIZE, packed_size).map_err(|e| e.to_string())?;
            out_t.SetUINT64(&MF_MT_FRAME_RATE, packed_fps).map_err(|e| e.to_string())?;
            out_t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, packed_par).map_err(|e| e.to_string())?;
            let _ = out_t.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32);
            mft.SetOutputType(0, &out_t, 0).map_err(|e| format!("SetOutputType(H264) failed: {e}"))?;

            // Input type (NV12)
            let in_t = MFCreateMediaType().map_err(|e| e.to_string())?;
            in_t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| e.to_string())?;
            in_t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(|e| e.to_string())?;
            in_t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(|e| e.to_string())?;
            in_t.SetUINT64(&MF_MT_FRAME_SIZE, packed_size).map_err(|e| e.to_string())?;
            in_t.SetUINT64(&MF_MT_FRAME_RATE, packed_fps).map_err(|e| e.to_string())?;
            in_t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, packed_par).map_err(|e| e.to_string())?;
            mft.SetInputType(0, &in_t, 0).map_err(|e| format!("SetInputType(NV12) failed: {e}"))?;

            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);

            let event_gen = if is_async { mft.cast::<IMFMediaEventGenerator>().ok() } else { None };
            let nv12_buf = vec![0u8; (w as usize) * (h as usize) * 3 / 2];

            Ok(Self {
                mft,
                event_gen,
                codec_api,
                width: w,
                height: h,
                fps,
                is_hardware,
                nv12_buf,
                frame_idx: 0,
                _mf: MfGuard { com_ok, mf_ok },
            })
        }
    }

    pub fn force_keyframe(&self) {
        if let Some(api) = &self.codec_api {
            let v = VARIANT::from(1u32);
            unsafe {
                let _ = api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &v);
            }
        }
    }

    pub fn encode_bgra(&mut self, bgra: &[u8], src_w: u32, src_h: u32) -> Result<Vec<EncodedPacket>, String> {
        bgra_to_nv12_scaled(bgra, src_w as usize, src_h as usize, &mut self.nv12_buf, self.width as usize, self.height as usize);
        let dur = 10_000_000i64 / i64::from(self.fps);
        let pts = (self.frame_idx as i64) * dur;
        self.frame_idx += 1;

        unsafe {
            let sample = MFCreateSample().map_err(|e| e.to_string())?;
            let buf = MFCreateMemoryBuffer(self.nv12_buf.len() as u32).map_err(|e| e.to_string())?;
            let mut ptr = std::ptr::null_mut();
            buf.Lock(&mut ptr, None, None).map_err(|e| e.to_string())?;
            copy_nonoverlapping(self.nv12_buf.as_ptr(), ptr, self.nv12_buf.len());
            buf.Unlock().map_err(|e| e.to_string())?;
            buf.SetCurrentLength(self.nv12_buf.len() as u32).map_err(|e| e.to_string())?;
            sample.AddBuffer(&buf).map_err(|e| e.to_string())?;
            let _ = sample.SetSampleTime(pts);
            let _ = sample.SetSampleDuration(dur);

            let mut out_packets = Vec::new();
            if let Some(ev_gen) = self.event_gen.clone() {
                // Async hardware MFT (NVENC / QSV / AMF)
                let mut fed = false;
                for _ in 0..16 {
                    let Ok(ev) = ev_gen.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)) else { break };
                    let kind = ev.GetType().unwrap_or(0);
                    if kind == METransformNeedInput.0 as u32 {
                        if !fed {
                            let _ = self.mft.ProcessInput(0, &sample, 0);
                            fed = true;
                        } else {
                            break;
                        }
                    } else if kind == METransformHaveOutput.0 as u32 {
                        if let Some(pkt) = self.pull_output_sample() {
                            out_packets.push(pkt);
                        }
                        if fed {
                            break;
                        }
                    }
                }
            } else {
                // Synchronous MFT
                self.mft.ProcessInput(0, &sample, 0).map_err(|e| format!("ProcessInput failed: {e}"))?;
                for _ in 0..4 {
                    match self.pull_output_sample() {
                        Some(pkt) => out_packets.push(pkt),
                        None => break,
                    }
                }
            }
            Ok(out_packets)
        }
    }

    unsafe fn pull_output_sample(&self) -> Option<EncodedPacket> {
        unsafe {
            let info = self.mft.GetOutputStreamInfo(0).ok()?;
            let provides = (info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0;
            let pre = if provides {
                None
            } else {
                let s = MFCreateSample().ok()?;
                let b = MFCreateMemoryBuffer(info.cbSize.max(512 * 1024)).ok()?;
                s.AddBuffer(&b).ok()?;
                Some(s)
            };
            let mut out_buf = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(pre),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            let hr = self.mft.ProcessOutput(0, &mut out_buf, &mut status);
            let sample = std::mem::ManuallyDrop::take(&mut out_buf[0].pSample);
            let _ev = std::mem::ManuallyDrop::take(&mut out_buf[0].pEvents);
            if hr.is_err() {
                return None;
            }
            let s = sample?;
            let keyframe = s.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            let mb = s.ConvertToContiguousBuffer().ok()?;
            let mut p = std::ptr::null_mut();
            let mut len = 0u32;
            mb.Lock(&mut p, None, Some(&mut len)).ok()?;
            let data = std::slice::from_raw_parts(p, len as usize).to_vec();
            let _ = mb.Unlock();
            Some(EncodedPacket { keyframe, data })
        }
    }
}

impl Drop for H264Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
        }
    }
}

/// Low-latency Windows Media Foundation H.264 Decoder for Client PC.
pub struct H264Decoder {
    mft: IMFTransform,
    width: u32,
    height: u32,
    stride: i32,
    // Declared LAST so `mft` releases BEFORE MFShutdown/CoUninitialize.
    _mf: MfGuard,
}

impl H264Decoder {
    pub fn new(width: u32, height: u32) -> Result<Self, String> {
        unsafe {
            let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            let mf_ok = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).is_ok();
            if !mf_ok {
                if com_ok {
                    CoUninitialize();
                }
                return Err(String::from("MFStartup failed"));
            }
            let mft: IMFTransform = CoCreateInstance(&CLSID_H264_DECODER_MFT, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("H.264 decoder error: {e}"))?;
            if let Ok(attrs) = mft.GetAttributes() {
                let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            let in_t = MFCreateMediaType().map_err(|e| e.to_string())?;
            in_t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| e.to_string())?;
            in_t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).map_err(|e| e.to_string())?;
            let _ = in_t.SetUINT64(&MF_MT_FRAME_SIZE, (u64::from(width) << 32) | u64::from(height));
            mft.SetInputType(0, &in_t, 0).map_err(|e| e.to_string())?;

            let mut dec = Self { mft, width, height, stride: width as i32, _mf: MfGuard { com_ok, mf_ok } };
            dec.configure_nv12()?;
            let _ = dec.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = dec.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
            Ok(dec)
        }
    }

    fn configure_nv12(&mut self) -> Result<(), String> {
        unsafe {
            for idx in 0..16 {
                let Ok(out_t) = self.mft.GetOutputAvailableType(0, idx) else { break };
                let Ok(sub) = out_t.GetGUID(&MF_MT_SUBTYPE) else { continue };
                if sub == MFVideoFormat_NV12 {
                    self.mft.SetOutputType(0, &out_t, 0).map_err(|e| e.to_string())?;
                    if let Ok(sz) = out_t.GetUINT64(&MF_MT_FRAME_SIZE) {
                        let w = (sz >> 32) as u32;
                        let h = (sz & 0xffff_ffff) as u32;
                        if w > 0 && h > 0 {
                            self.width = w;
                            self.height = h;
                        }
                    }
                    self.stride = out_t
                        .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                        .map(|v| v as i32)
                        .unwrap_or(self.width as i32)
                        .abs()
                        .max(self.width as i32);
                    return Ok(());
                }
            }
            Err(String::from("NV12 output unavailable"))
        }
    }

    pub fn decode(&mut self, annex_b: &[u8], pts_us: u64) -> Result<Vec<DecodedFrame>, String> {
        if annex_b.is_empty() {
            return Ok(Vec::new());
        }
        unsafe {
            let sample = MFCreateSample().map_err(|e| e.to_string())?;
            let buf = MFCreateMemoryBuffer(annex_b.len() as u32).map_err(|e| e.to_string())?;
            let mut ptr = std::ptr::null_mut();
            buf.Lock(&mut ptr, None, None).map_err(|e| e.to_string())?;
            copy_nonoverlapping(annex_b.as_ptr(), ptr, annex_b.len());
            buf.Unlock().map_err(|e| e.to_string())?;
            buf.SetCurrentLength(annex_b.len() as u32).map_err(|e| e.to_string())?;
            sample.AddBuffer(&buf).map_err(|e| e.to_string())?;
            let _ = sample.SetSampleTime((pts_us * 10) as i64);
            let _ = self.mft.ProcessInput(0, &sample, 0);

            let mut frames = Vec::new();
            for _ in 0..8 {
                let info = self.mft.GetOutputStreamInfo(0).map_err(|e| e.to_string())?;
                let provides = (info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0;
                let pre = if provides {
                    None
                } else {
                    let s = MFCreateSample().map_err(|e| e.to_string())?;
                    let b = MFCreateMemoryBuffer(info.cbSize.max(self.width * self.height * 2)).map_err(|e| e.to_string())?;
                    s.AddBuffer(&b).map_err(|e| e.to_string())?;
                    Some(s)
                };
                let mut out_buf = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: std::mem::ManuallyDrop::new(pre),
                    dwStatus: 0,
                    pEvents: std::mem::ManuallyDrop::new(None),
                }];
                let mut status = 0u32;
                let hr = self.mft.ProcessOutput(0, &mut out_buf, &mut status);
                let sample_out = std::mem::ManuallyDrop::take(&mut out_buf[0].pSample);
                let _ev = std::mem::ManuallyDrop::take(&mut out_buf[0].pEvents);

                match hr {
                    Ok(()) => {
                        if let Some(s) = sample_out
                            && let Ok(mb) = s.ConvertToContiguousBuffer()
                        {
                            let mut p = std::ptr::null_mut();
                            let mut len = 0u32;
                            if mb.Lock(&mut p, None, Some(&mut len)).is_ok() {
                                let nv12 = std::slice::from_raw_parts(p, len as usize);
                                let bgra = nv12_to_bgra(nv12, self.width as usize, self.height as usize, self.stride as usize);
                                let _ = mb.Unlock();
                                frames.push(DecodedFrame { width: self.width, height: self.height, bgra });
                            }
                        }
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        let _ = self.configure_nv12();
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                    Err(_) => break,
                }
            }
            Ok(frames)
        }
    }
}

impl Drop for H264Decoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
        }
    }
}

/// Fast single-pass BGRA -> NV12 converter with optional exact-aspect scaling (1080p / Native).
pub fn bgra_to_nv12_scaled(src: &[u8], sw: usize, sh: usize, dst: &mut [u8], dw: usize, dh: usize) {
    if src.len() < sw * sh * 4 || dst.len() < dw * dh * 3 / 2 {
        return;
    }
    let uv_base = dw * dh;
    for y in 0..dh {
        let sy = (y * sh) / dh;
        let srow = sy * sw * 4;
        let yrow = y * dw;
        let uv_write = (y & 1) == 0;
        let uvrow = uv_base + (y >> 1) * dw;

        for x in 0..dw {
            let sx = (x * sw) / dw;
            let si = srow + sx * 4;
            let b = i32::from(src[si]);
            let g = i32::from(src[si + 1]);
            let r = i32::from(src[si + 2]);
            let yv = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(0, 255) as u8;
            dst[yrow + x] = yv;
            if uv_write && (x & 1) == 0 {
                let u = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
                let v = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
                dst[uvrow + x] = u;
                dst[uvrow + x + 1] = v;
            }
        }
    }
}

pub fn nv12_to_bgra(nv12: &[u8], w: usize, h: usize, stride: usize) -> Vec<u8> {
    let mut out = vec![0u8; w * h * 4];
    let uv_base = stride * h;
    if nv12.len() < uv_base + stride * (h / 2) {
        return out;
    }
    for y in 0..h {
        let yrow = y * stride;
        let uvrow = uv_base + (y >> 1) * stride;
        let drow = y * w * 4;
        for x in 0..w {
            let yv = (i32::from(nv12[yrow + x]) - 16).max(0) * 298;
            let ui = uvrow + (x & !1);
            let u = i32::from(nv12[ui]) - 128;
            let v = i32::from(nv12[ui + 1]) - 128;
            let di = drow + x * 4;
            out[di] = ((yv + 516 * u + 128) >> 8).clamp(0, 255) as u8;
            out[di + 1] = ((yv - 100 * u - 208 * v + 128) >> 8).clamp(0, 255) as u8;
            out[di + 2] = ((yv + 409 * v + 128) >> 8).clamp(0, 255) as u8;
            out[di + 3] = 255;
        }
    }
    out
}

pub fn probe_hw_encoder_available() -> bool {
    H264Encoder::new(640, 360, 60, 4).map(|e| e.is_hardware).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_nv12_roundtrip_preserves_color() {
        let (w, h) = (8, 8);
        let mut src = vec![0u8; w * h * 4];
        for px in src.chunks_exact_mut(4) {
            px[0] = 200; // B
            px[1] = 120; // G
            px[2] = 60;  // R
            px[3] = 255;
        }
        let mut nv12 = vec![0u8; w * h * 3 / 2];
        bgra_to_nv12_scaled(&src, w, h, &mut nv12, w, h);
        let back = nv12_to_bgra(&nv12, w, h, w);
        assert!((back[0] as i32 - 200).abs() <= 10);
        assert!((back[1] as i32 - 120).abs() <= 10);
        assert!((back[2] as i32 - 60).abs() <= 10);
    }

    #[test]
    fn h264_encoder_and_decoder_live_roundtrip() {
        let mut enc = H264Encoder::new(320, 180, 60, 4).expect("H264Encoder should init on Windows");
        let mut dec = H264Decoder::new(320, 180).expect("H264Decoder should init on Windows");
        let mut bgra = vec![0u8; 320 * 180 * 4];
        for (i, px) in bgra.chunks_exact_mut(4).enumerate() {
            px[0] = (i % 255) as u8;
            px[1] = 100;
            px[2] = 180;
            px[3] = 255;
        }
        enc.force_keyframe();
        let mut decoded_any = false;
        for f in 0..8u64 {
            let pkts = enc.encode_bgra(&bgra, 320, 180).unwrap();
            for p in pkts {
                let frames = dec.decode(&p.data, f * 16_666).unwrap();
                if !frames.is_empty() {
                    decoded_any = true;
                }
            }
        }
        assert!(decoded_any, "Expected at least one decoded H.264 frame");
    }
}
