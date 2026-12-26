//! Ultra-compact binary wire protocol inside the ChaCha20-Poly1305 encrypted tunnel.

pub const MSG_VIDEO_H264: u8 = 0x01;
pub const MSG_AUDIO_PCM: u8 = 0x02;
pub const MSG_MOUSE_MOVE: u8 = 0x03;
pub const MSG_MOUSE_BTN: u8 = 0x04;
pub const MSG_MOUSE_WHEEL: u8 = 0x05;
pub const MSG_KEY_EVENT: u8 = 0x06;
pub const MSG_CLIPBOARD: u8 = 0x07;
pub const MSG_SEND_SAS: u8 = 0x08;
pub const MSG_REQUEST_IDR: u8 = 0x09;
pub const MSG_PING: u8 = 0x0A;
pub const MSG_PONG: u8 = 0x0B;
pub const MSG_HOST_INFO: u8 = 0x0C;

pub const VIDEO_FLAG_CONFIG: u8 = 0x01;
pub const VIDEO_FLAG_KEYFRAME: u8 = 0x02;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    VideoH264 { flags: u8, ts_us: u64, width: u16, height: u16, data: Vec<u8> },
    AudioPcm { ts_us: u64, pcm: Vec<u8> },
    MouseMove { norm_x: u16, norm_y: u16 },
    MouseButton { button: u8, down: bool, norm_x: u16, norm_y: u16 },
    MouseWheel { delta_y: i16, delta_x: i16 },
    KeyEvent { scancode: u16, extended: bool, down: bool },
    Clipboard(String),
    SendSas,
    RequestIdr,
    Ping(u64),
    Pong(u64),
    HostInfo { width: u16, height: u16, uac_ready: bool, hw_encoder: bool, name: String },
}

impl Message {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Message::VideoH264 { flags, ts_us, width, height, data } => {
                let mut v = Vec::with_capacity(14 + data.len());
                v.push(MSG_VIDEO_H264);
                v.push(*flags);
                v.extend_from_slice(&ts_us.to_be_bytes());
                v.extend_from_slice(&width.to_be_bytes());
                v.extend_from_slice(&height.to_be_bytes());
                v.extend_from_slice(data);
                v
            }
            Message::AudioPcm { ts_us, pcm } => {
                let mut v = Vec::with_capacity(9 + pcm.len());
                v.push(MSG_AUDIO_PCM);
                v.extend_from_slice(&ts_us.to_be_bytes());
                v.extend_from_slice(pcm);
                v
            }
            Message::MouseMove { norm_x, norm_y } => {
                let mut v = Vec::with_capacity(5);
                v.push(MSG_MOUSE_MOVE);
                v.extend_from_slice(&norm_x.to_be_bytes());
                v.extend_from_slice(&norm_y.to_be_bytes());
                v
            }
            Message::MouseButton { button, down, norm_x, norm_y } => {
                let mut v = Vec::with_capacity(7);
                v.push(MSG_MOUSE_BTN);
                v.push(*button);
                v.push(u8::from(*down));
                v.extend_from_slice(&norm_x.to_be_bytes());
                v.extend_from_slice(&norm_y.to_be_bytes());
                v
            }
            Message::MouseWheel { delta_y, delta_x } => {
                let mut v = Vec::with_capacity(5);
                v.push(MSG_MOUSE_WHEEL);
                v.extend_from_slice(&delta_y.to_be_bytes());
                v.extend_from_slice(&delta_x.to_be_bytes());
                v
            }
            Message::KeyEvent { scancode, extended, down } => {
                let mut v = Vec::with_capacity(5);
                v.push(MSG_KEY_EVENT);
                v.extend_from_slice(&scancode.to_be_bytes());
                v.push(u8::from(*extended));
                v.push(u8::from(*down));
                v
            }
            Message::Clipboard(s) => {
                let bytes = s.as_bytes();
                let take = bytes.len().min(64 * 1024);
                let mut v = Vec::with_capacity(1 + take);
                v.push(MSG_CLIPBOARD);
                v.extend_from_slice(&bytes[..take]);
                v
            }
            Message::SendSas => vec![MSG_SEND_SAS],
            Message::RequestIdr => vec![MSG_REQUEST_IDR],
            Message::Ping(t) => {
                let mut v = Vec::with_capacity(9);
                v.push(MSG_PING);
                v.extend_from_slice(&t.to_be_bytes());
                v
            }
            Message::Pong(t) => {
                let mut v = Vec::with_capacity(9);
                v.push(MSG_PONG);
                v.extend_from_slice(&t.to_be_bytes());
                v
            }
            Message::HostInfo { width, height, uac_ready, hw_encoder, name } => {
                let nb = name.as_bytes();
                let take = nb.len().min(128);
                let mut v = Vec::with_capacity(7 + take);
                v.push(MSG_HOST_INFO);
                v.extend_from_slice(&width.to_be_bytes());
                v.extend_from_slice(&height.to_be_bytes());
                v.push(u8::from(*uac_ready));
                v.push(u8::from(*hw_encoder));
                v.extend_from_slice(&nb[..take]);
                v
            }
        }
    }

    pub fn decode(buf: &[u8]) -> Option<Self> {
        let &kind = buf.first()?;
        let p = &buf[1..];
        match kind {
            MSG_VIDEO_H264 if p.len() >= 13 => Some(Message::VideoH264 {
                flags: p[0],
                ts_us: u64::from_be_bytes(p[1..9].try_into().ok()?),
                width: u16::from_be_bytes([p[9], p[10]]),
                height: u16::from_be_bytes([p[11], p[12]]),
                data: p[13..].to_vec(),
            }),
            MSG_AUDIO_PCM if p.len() >= 8 => Some(Message::AudioPcm {
                ts_us: u64::from_be_bytes(p[0..8].try_into().ok()?),
                pcm: p[8..].to_vec(),
            }),
            MSG_MOUSE_MOVE if p.len() >= 4 => Some(Message::MouseMove {
                norm_x: u16::from_be_bytes([p[0], p[1]]),
                norm_y: u16::from_be_bytes([p[2], p[3]]),
            }),
            MSG_MOUSE_BTN if p.len() >= 6 => Some(Message::MouseButton {
                button: p[0],
                down: p[1] != 0,
                norm_x: u16::from_be_bytes([p[2], p[3]]),
                norm_y: u16::from_be_bytes([p[4], p[5]]),
            }),
            MSG_MOUSE_WHEEL if p.len() >= 4 => Some(Message::MouseWheel {
                delta_y: i16::from_be_bytes([p[0], p[1]]),
                delta_x: i16::from_be_bytes([p[2], p[3]]),
            }),
            MSG_KEY_EVENT if p.len() >= 4 => Some(Message::KeyEvent {
                scancode: u16::from_be_bytes([p[0], p[1]]),
                extended: p[2] != 0,
                down: p[3] != 0,
            }),
            MSG_CLIPBOARD => Some(Message::Clipboard(String::from_utf8_lossy(p).into_owned())),
            MSG_SEND_SAS => Some(Message::SendSas),
            MSG_REQUEST_IDR => Some(Message::RequestIdr),
            MSG_PING if p.len() >= 8 => Some(Message::Ping(u64::from_be_bytes(p[0..8].try_into().ok()?))),
            MSG_PONG if p.len() >= 8 => Some(Message::Pong(u64::from_be_bytes(p[0..8].try_into().ok()?))),
            MSG_HOST_INFO if p.len() >= 6 => Some(Message::HostInfo {
                width: u16::from_be_bytes([p[0], p[1]]),
                height: u16::from_be_bytes([p[2], p[3]]),
                uac_ready: p[4] != 0,
                hw_encoder: p[5] != 0,
                name: String::from_utf8_lossy(&p[6..]).into_owned(),
            }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_roundtrip() {
        let msgs = vec![
            Message::VideoH264 { flags: VIDEO_FLAG_KEYFRAME, ts_us: 123456, width: 1920, height: 1080, data: vec![0, 0, 0, 1, 0x65] },
            Message::MouseButton { button: 0, down: true, norm_x: 32768, norm_y: 16384 },
            Message::KeyEvent { scancode: 0x1E, extended: false, down: true },
            Message::SendSas,
            Message::Ping(999_888),
            Message::HostInfo { width: 1920, height: 1080, uac_ready: true, hw_encoder: true, name: String::from("HOME-PC") },
        ];
        for m in msgs {
            let enc = m.encode();
            assert_eq!(Message::decode(&enc).unwrap(), m);
        }
    }
}
