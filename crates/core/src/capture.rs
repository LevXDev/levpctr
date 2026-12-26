//! Zero-lag DXGI Desktop Duplication (D3D11) with seamless UAC Secure Desktop (Winlogon) fallback.
use std::ptr::copy_nonoverlapping;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::StationsAndDesktops::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::Interface;

pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub bgra: Vec<u8>,
}

/// Switches the calling thread to whichever desktop is currently receiving user input
/// (`Default` desktop or `Winlogon` UAC / Lock Screen Secure Desktop).
/// Returns true if we are currently on a Secure Desktop (e.g. UAC prompt or Lock Screen).
pub fn sync_thread_to_input_desktop() -> bool {
    unsafe {
        let Ok(hdesk) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(0x01FF)) else {
            return false;
        };
        let mut name_buf = [0u16; 128];
        let mut needed = 0u32;
        let _ = GetUserObjectInformationW(
            HANDLE(hdesk.0),
            UOI_NAME,
            Some(name_buf.as_mut_ptr().cast()),
            (name_buf.len() * 2) as u32,
            Some(&mut needed),
        );
        let len = name_buf.iter().position(|&c| c == 0).unwrap_or(0);
        let desk_name = String::from_utf16_lossy(&name_buf[..len]);
        let _ = SetThreadDesktop(hdesk);
        let _ = CloseDesktop(hdesk);
        !desk_name.eq_ignore_ascii_case("Default")
    }
}

pub struct ScreenCapturer {
    device: Option<ID3D11Device>,
    context: Option<ID3D11DeviceContext>,
    dupl: Option<IDXGIOutputDuplication>,
    staging: Option<ID3D11Texture2D>,
    width: u32,
    height: u32,
    bgra: Vec<u8>,
    last_frame_valid: bool,
}

impl ScreenCapturer {
    pub fn new() -> Self {
        let mut cap = Self {
            device: None,
            context: None,
            dupl: None,
            staging: None,
            width: 1920,
            height: 1080,
            bgra: Vec::new(),
            last_frame_valid: false,
        };
        let _ = cap.init_dxgi();
        cap
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn init_dxgi(&mut self) -> Result<(), String> {
        self.dupl = None;
        self.staging = None;
        unsafe {
            let mut device = None;
            let mut context = None;
            let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|e| format!("D3D11CreateDevice failed: {e}"))?;

            let device = device.ok_or("No D3D11 device")?;
            let context = context.ok_or("No D3D11 context")?;
            let dxgi_dev: IDXGIDevice = device.cast().map_err(|e| e.to_string())?;
            let adapter = dxgi_dev.GetAdapter().map_err(|e| e.to_string())?;
            let output = adapter.EnumOutputs(0).map_err(|e| e.to_string())?;
            let output1: IDXGIOutput1 = output.cast().map_err(|e| e.to_string())?;
            let dupl = output1.DuplicateOutput(&device).map_err(|e| format!("DuplicateOutput failed: {e}"))?;

            let desc = dupl.GetDesc();
            let w = desc.ModeDesc.Width.max(64);
            let h = desc.ModeDesc.Height.max(64);

            let tex_desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut staging = None;
            device.CreateTexture2D(&tex_desc, None, Some(&mut staging)).map_err(|e| e.to_string())?;

            self.width = w;
            self.height = h;
            self.bgra.resize((w as usize) * (h as usize) * 4, 0);
            self.device = Some(device);
            self.context = Some(context);
            self.dupl = Some(dupl);
            self.staging = staging;
            Ok(())
        }
    }

    /// Captures the current screen frame. Uses GPU DXGI Duplication on the normal desktop (<1 ms),
    /// and seamlessly switches to GDI Secure Desktop capture whenever a UAC prompt or Lock Screen opens.
    /// Returns `Ok(Some(...))` on new frame, `Ok(None)` if nothing changed within `timeout_ms`.
    pub fn grab(&mut self, timeout_ms: u32, force_frame: bool) -> Result<Option<CapturedFrame>, String> {
        let on_secure = sync_thread_to_input_desktop();
        if on_secure {
            self.dupl = None;
            return self.grab_gdi_secure().map(Some);
        }

        if self.dupl.is_none() && self.init_dxgi().is_err() {
            return self.grab_gdi_secure().map(Some);
        }

        let res = self.grab_dxgi_inner(timeout_ms);
        match res {
            Ok(Some(())) => {
                self.last_frame_valid = true;
                Ok(Some(CapturedFrame {
                    width: self.width,
                    height: self.height,
                    stride: (self.width as usize) * 4,
                    bgra: self.bgra.clone(),
                }))
            }
            Ok(None) => {
                if force_frame && self.last_frame_valid {
                    Ok(Some(CapturedFrame {
                        width: self.width,
                        height: self.height,
                        stride: (self.width as usize) * 4,
                        bgra: self.bgra.clone(),
                    }))
                } else if force_frame {
                    self.grab_gdi_secure().map(Some)
                } else {
                    Ok(None)
                }
            }
            Err(access_lost) => {
                if access_lost {
                    self.dupl = None;
                }
                self.grab_gdi_secure().map(Some)
            }
        }
    }

    fn grab_dxgi_inner(&mut self, timeout_ms: u32) -> Result<Option<()>, bool> {
        unsafe {
            let (Some(dupl), Some(ctx), Some(staging)) = (&self.dupl, &self.context, &self.staging) else {
                return Err(true);
            };
            let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            match dupl.AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST || e.code() == E_ACCESSDENIED => return Err(true),
                Err(_) => return Err(false),
            }

            let copy_ok = if let Some(res) = resource
                && let Ok(tex) = res.cast::<ID3D11Texture2D>()
            {
                ctx.CopyResource(staging, &tex);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                if ctx.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).is_ok() {
                    let row_bytes = (self.width as usize) * 4;
                    let src_pitch = mapped.RowPitch as usize;
                    let src_base = mapped.pData.cast::<u8>();
                    for y in 0..(self.height as usize) {
                        copy_nonoverlapping(
                            src_base.add(y * src_pitch),
                            self.bgra.as_mut_ptr().add(y * row_bytes),
                            row_bytes,
                        );
                    }
                    ctx.Unmap(staging, 0);
                    true
                } else {
                    false
                }
            } else {
                false
            };

            let _ = dupl.ReleaseFrame();
            if copy_ok { Ok(Some(())) } else { Ok(None) }
        }
    }

    /// Works on both Default desktop and Winlogon Secure Desktop (UAC prompts & Lock Screen when running as SYSTEM).
    fn grab_gdi_secure(&mut self) -> Result<CapturedFrame, String> {
        unsafe {
            let w = GetSystemMetrics(SM_CXSCREEN).max(64) as u32;
            let h = GetSystemMetrics(SM_CYSCREEN).max(64) as u32;
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return Err(String::from("GetDC failed"));
            }
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            let bmp = CreateCompatibleBitmap(screen_dc, w as i32, h as i32);
            let old = SelectObject(mem_dc, bmp.into());
            let _ = BitBlt(mem_dc, 0, 0, w as i32, h as i32, Some(screen_dc), 0, 0, SRCCOPY | CAPTUREBLT);

            // Overlay hardware cursor cleanly on Secure Desktop too
            let mut ci = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
            if GetCursorInfo(&mut ci).is_ok() && (ci.flags.0 & CURSOR_SHOWING.0) != 0 && !ci.hCursor.is_invalid() {
                let mut ii = ICONINFO::default();
                if GetIconInfo(HICON(ci.hCursor.0), &mut ii).is_ok() {
                    let cx = ci.ptScreenPos.x - ii.xHotspot as i32;
                    let cy = ci.ptScreenPos.y - ii.yHotspot as i32;
                    let _ = DrawIconEx(mem_dc, cx, cy, HICON(ci.hCursor.0), 0, 0, 0, None, DI_NORMAL);
                    if !ii.hbmColor.is_invalid() {
                        let _ = DeleteObject(ii.hbmColor.into());
                    }
                    if !ii.hbmMask.is_invalid() {
                        let _ = DeleteObject(ii.hbmMask.into());
                    }
                }
            }

            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
            GetDIBits(mem_dc, bmp, 0, h, Some(bgra.as_mut_ptr().cast()), &mut bmi, DIB_RGB_COLORS);

            SelectObject(mem_dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);

            self.width = w;
            self.height = h;
            self.bgra = bgra.clone();
            self.last_frame_valid = true;

            Ok(CapturedFrame { width: w, height: h, stride: (w as usize) * 4, bgra })
        }
    }
}

impl Default for ScreenCapturer {
    fn default() -> Self {
        Self::new()
    }
}
