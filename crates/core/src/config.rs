//! Persistent configuration shared cleanly between LevPCTR UI and the Windows SYSTEM service.
use rand::Rng;
use std::path::PathBuf;

pub const DEFAULT_PORT: u16 = 48210;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedPeer {
    pub name: String,
    pub address: String,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub host_password: String,
    pub host_port: u16,
    pub upnp_enabled: bool,
    pub auto_host: bool,
    pub bitrate_mbps: u8,
    pub target_fps: u8,
    pub native_res: bool,
    pub audio_enabled: bool,
    pub saved_peers: Vec<SavedPeer>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            host_password: generate_password(),
            host_port: DEFAULT_PORT,
            upnp_enabled: true,
            auto_host: true,
            bitrate_mbps: 12,
            target_fps: 60,
            native_res: false,
            audio_enabled: true,
            saved_peers: Vec::new(),
        }
    }
}

pub fn generate_password() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut rng = rand::thread_rng();
    (0..8)
        .map(|_| ALPHABET[rng.gen_range(0..ALPHABET.len())] as char)
        .collect()
}

pub fn shared_config_path() -> PathBuf {
    let base = std::env::var_os("ProgramData")
        .or_else(|| std::env::var_os("APPDATA"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("LevPCTR").join("config.ini")
}

impl Config {
    pub fn load() -> Self {
        let path = shared_config_path();
        let Ok(raw) = std::fs::read_to_string(&path) else {
            let cfg = Self::default();
            let _ = cfg.save();
            return cfg;
        };
        Self::parse(&raw)
    }

    pub fn parse(raw: &str) -> Self {
        let mut cfg = Self::default();
        cfg.saved_peers.clear();
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((k, v)) = trimmed.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            match k {
                "host_password" if !v.is_empty() => cfg.host_password = v.to_owned(),
                "host_port" => {
                    if let Ok(p) = v.parse::<u16>()
                        && p >= 1024
                    {
                        cfg.host_port = p;
                    }
                }
                "upnp_enabled" => cfg.upnp_enabled = v == "1" || v.eq_ignore_ascii_case("true"),
                "auto_host" => cfg.auto_host = v == "1" || v.eq_ignore_ascii_case("true"),
                "bitrate_mbps" => {
                    if let Ok(b) = v.parse::<u8>() {
                        cfg.bitrate_mbps = b.clamp(4, 30);
                    }
                }
                "target_fps" => {
                    if let Ok(f) = v.parse::<u8>() {
                        cfg.target_fps = if f >= 90 { 120 } else { 60 };
                    }
                }
                "native_res" => cfg.native_res = v == "1" || v.eq_ignore_ascii_case("true"),
                "audio_enabled" => cfg.audio_enabled = v == "1" || v.eq_ignore_ascii_case("true"),
                "peer" => {
                    if let Some((name, addr)) = v.split_once('|')
                        && !addr.trim().is_empty()
                    {
                        cfg.saved_peers.push(SavedPeer {
                            name: name.trim().to_owned(),
                            address: addr.trim().to_owned(),
                        });
                    }
                }
                _ => {}
            }
        }
        cfg
    }

    pub fn serialize(&self) -> String {
        let mut out = String::new();
        out.push_str("# LevPCTR Shared Configuration\n");
        out.push_str(&format!("host_password={}\n", self.host_password.replace(['\r', '\n'], "")));
        out.push_str(&format!("host_port={}\n", self.host_port));
        out.push_str(&format!("upnp_enabled={}\n", u8::from(self.upnp_enabled)));
        out.push_str(&format!("auto_host={}\n", u8::from(self.auto_host)));
        out.push_str(&format!("bitrate_mbps={}\n", self.bitrate_mbps));
        out.push_str(&format!("target_fps={}\n", self.target_fps));
        out.push_str(&format!("native_res={}\n", u8::from(self.native_res)));
        out.push_str(&format!("audio_enabled={}\n", u8::from(self.audio_enabled)));
        for p in self.saved_peers.iter().take(6) {
            let n = p.name.replace(['|', '\r', '\n'], " ");
            let a = p.address.replace(['|', '\r', '\n'], "");
            out.push_str(&format!("peer={n}|{a}\n"));
        }
        out
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = shared_config_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, self.serialize())
    }

    pub fn remember_peer(&mut self, name: &str, address: &str) {
        let addr = address.trim().to_owned();
        if addr.is_empty() {
            return;
        }
        let label = if name.trim().is_empty() { addr.clone() } else { name.trim().to_owned() };
        self.saved_peers.retain(|p| !p.address.eq_ignore_ascii_case(&addr));
        self.saved_peers.insert(0, SavedPeer { name: label, address: addr });
        self.saved_peers.truncate(4);
        let _ = self.save();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrips_cleanly() {
        let mut cfg = Config::default();
        cfg.host_password = String::from("HOME9922");
        cfg.bitrate_mbps = 16;
        cfg.saved_peers.push(SavedPeer {
            name: String::from("Home RTX PC"),
            address: String::from("105.158.12.34:48210"),
        });
        let parsed = Config::parse(&cfg.serialize());
        assert_eq!(parsed.host_password, "HOME9922");
        assert_eq!(parsed.bitrate_mbps, 16);
        assert_eq!(parsed.target_fps, 60);
        assert_eq!(parsed.saved_peers.len(), 1);
        assert_eq!(parsed.saved_peers[0].name, "Home RTX PC");
    }
}
