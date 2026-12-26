<p align="center">
  <img src="assets/logo.png" width="116" alt="LevPCTR logo">
</p>

<h1 align="center">LevPCTR</h1>

<p align="center">
  <b>Ultra-Low-Latency 1080p · 60 FPS Remote PC Control in Pure Rust — with Full UAC ("Yes/OK") &amp; Lock Screen Access.</b><br>
  Leave it on your Home PC, connect from a café or anywhere in the world — <b>0.59 MB</b> native Windows binary, end-to-end encrypted, zero subscriptions, zero ads.
</p>

<p align="center">
  <img src="docs/badges/hero-strip.svg" width="560" alt="Home PC UAC Ready to Café Remote PC at 1080p 60 FPS E2E">
</p>

<br>

<p align="center">
  <a href="https://github.com/thelevi34/levpctr/releases/download/v1.0.0/LevPCTRSetup.exe">
    <img src="docs/badges/btn-setup.svg" height="62" alt="Download Windows Installer (LevPCTRSetup.exe)">
  </a>
  &nbsp;&nbsp;
  <a href="https://github.com/thelevi34/levpctr/releases/download/v1.0.0/LevPCTR.exe">
    <img src="docs/badges/btn-portable.svg" height="62" alt="Download Portable EXE (LevPCTR.exe)">
  </a>
</p>

<p align="center">
  <a href="https://github.com/thelevi34/levpctr/releases/latest"><b>Release v1.0.0</b></a> ·
  <a href="#why-levpctr-is-different">Why LevPCTR?</a> ·
  <a href="#zero-lag-architecture">Architecture</a> ·
  <a href="#quick-start-home-pc--café-pc">Quick Start</a> ·
  <a href="#build-from-source">Build from Source</a>
</p>

---

## Screenshots

<p align="center">
  <img src="docs/screenshots/main-deck.png" width="56%" alt="LevPCTR Command Deck">
  <img src="docs/screenshots/setup-welcome.png" width="42%" alt="LevPCTR Setup Wizard">
</p>

---

## Why LevPCTR Is Different

| Feature | **LevPCTR (Rust)** | **TeamViewer / AnyDesk** | **Parsec** |
| :--- | :---: | :---: | :---: |
| **Price &amp; License** | **100% Free Forever (MIT)** | Paid / 5-min commercial timeout | Paid tiers / account required |
| **Binary Footprint** | **0.59 MB standalone EXE** | 60–120 MB bloated installer | ~80 MB |
| **1080p · 60 / 120 FPS Hardware GPU** | **Yes (NVENC / QSV / AMF)** | Often throttled / CPU-heavy | Yes |
| **Full UAC ("Yes / OK") &amp; Lock Screen Control** | **Yes (`LocalSystem` Service)** | Yes (paid / heavy service) | Limited without Warp |
| **Direct P2P (Zero Middleman Relay Lag)** | **Yes (Auto UPnP + Tailscale Mesh)** | Routed via cloud relays | STUN / Relay |
| **Account / Sign-In Required?** | **No — zero accounts, zero telemetry** | Mandatory account | Mandatory account |
| **End-to-End Encryption** | **X25519 + ChaCha20-Poly1305 AEAD** | Proprietary | DTLS |
| **Desktop Audio + Clipboard + `Ctrl+Alt+Del`** | **Yes (WASAPI 48 kHz + `SendSAS`)** | Yes | Yes |

---

## Zero-Lag Architecture

Every stage is written directly against native **Win32 / Direct3D 11 / Media Foundation / WASAPI** APIs in **pure Rust** — no Electron, no WebView, no Node.js, no garbage collector pauses:

```mermaid
flowchart LR
    A["DXGI Desktop Duplication\n(< 1 ms GPU Capture)\n+ Winlogon UAC Fallback"] --> B["Hardware H.264 MFT\n(NVENC / QSV / AMF)\nZero B-Frames · 60/120 FPS"]
    B --> C["X25519 + ChaCha20-Poly1305\nDirect TCP_NODELAY Tunnel\n(UPnP / Tailscale / LAN)"]
    C --> D["Low-Latency H.264 Decoder\n+ WASAPI 48kHz Audio\n+ Latest-Frame Render"]
    D --> E["Remote Mouse · Scancode Keys\nClipboard · Ctrl+Alt+Del (SendSAS)\n(< 1 ms Back-Channel)"]
    E --> A
```

### Engineering Highlights
- **Real Full UAC ("Yes / OK") &amp; Administrator Control:** When installed with the optional **`LevPCTRService`** (`LocalSystem`), LevPCTR automatically tracks Windows' active input desktop (`OpenInputDesktop` / `SetThreadDesktop`). The instant Windows switches to the **UAC Secure Desktop (`Winlogon`)** or **Lock Screen**, LevPCTR seamlessly switches capture &amp; input injection to the Secure Desktop so you never get a black screen and can click **"Yes"** on Administrator dialogs or trigger **`Ctrl+Alt+Del` (`sas.dll!SendSAS`)** remotely.
- **Military-Grade Security on Café Wi-Fi:** Every session performs an ephemeral **X25519 Diffie-Hellman** key exchange with a constant-time **SHA-256** challenge-response proof of your Access Password, followed by **ChaCha20-Poly1305** authenticated encryption on every video frame, audio packet, mouse click, keystroke, and clipboard transfer.
- **Zero-Lag Frame Policy:** `TCP_NODELAY`, hardware `CODECAPI_AVLowLatencyMode`, 0-frame lookahead, instant IDR keyframe recovery, and automatic stale-frame dropping keep input latency razor-sharp even on variable café Wi-Fi.
- **One App for Both PCs:** The exact same **`LevPCTR.exe`** runs on both your Home PC (left panel: **THIS PC**) and your Café / Remote PC (right panel: **CONNECT TO REMOTE PC**).

---

## Quick Start (Home PC → Café PC)

### 1. On Your Home PC (Once)
1. Download and run [**`LevPCTRSetup.exe`**](https://github.com/thelevi34/levpctr/releases/download/v1.0.0/LevPCTRSetup.exe) — leave **`Install UAC Full-Access Service & Firewall rule`** checked so you can control UAC prompts and unlock Windows remotely.
2. Open **LevPCTR** and note two things from the left panel (**THIS PC**):
   - Your **Connection Address** (`Public IP:48210` if `UPnP Active` is green, or your **`Mesh VPN`** IP if you run free [Tailscale](https://tailscale.com) on both PCs — ideal when your home ISP uses CGNAT!).
   - Your **Access Password** (auto-generated or click **New** to rotate).

### 2. From a Café or Any Other Windows PC
1. Run [**`LevPCTR.exe`**](https://github.com/thelevi34/levpctr/releases/download/v1.0.0/LevPCTR.exe) (portable `0.59 MB` — no installation needed!).
2. Enter your Home PC's **Address** and **Access Password** on the right panel.
3. Choose your profile (**1080p · 60 FPS · 12 Mbps · Audio ON** by default — or `8 Mbps` for slower café Wi-Fi) and click **`Connect & Control`**!
4. Inside the remote viewer: press **`F11`** for fullscreen, click **`Ctrl+Alt+Del`** to unlock a locked PC, or **`Clipboard`** to sync text instantly.

---

## Build from Source

Requirements: Windows 10/11 x64 and Rust (`x86_64-pc-windows-msvc`). Zero external DLLs or SDKs required.

```powershell
# Run all unit & live GPU H.264/Crypto tests and build LevPCTR.exe + LevPCTRSetup.exe into dist\
.\build.ps1 -Test
```

---

## Levser Rust Desktop Suite

- **[LevPCTR](https://github.com/thelevi34/levpctr)** — Ultra-low-latency 1080p 60fps Windows Remote PC Control with full UAC access
- **[Levroid Cast](https://github.com/thelevi34/levroid-cast)** — Free 1080p 60fps Android → Windows screen mirroring (Wi-Fi QR &amp; USB)
- **[LevserCast](https://github.com/thelevi34/levser-cast)** — Free iPhone / iPad / Mac AirPlay 2 receiver for Windows (60fps GPU, zero Bonjour)
- **[Levser Browser](https://github.com/thelevi34/levser-browser)** — Ultra-fast low-RAM Rust Windows browser with Brave `adblock-rust` &amp; Chrome extensions

---

## License

Licensed under the **MIT License** — see [LICENSE](LICENSE).
