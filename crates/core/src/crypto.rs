//! End-to-End Authenticated Encryption: Ephemeral X25519 + ChaCha20-Poly1305 + SHA-256 Auth Proof.
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use rand::RngCore;
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use x25519_dalek::{PublicKey, StaticSecret};

pub const MAGIC: [u8; 4] = *b"LPTR";
pub const VERSION: u8 = 1;
pub const MAX_RECORD_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionPrefs {
    pub max_width: u16,
    pub max_height: u16,
    pub fps: u8,
    pub bitrate_mbps: u8,
    pub audio: bool,
}

impl Default for SessionPrefs {
    fn default() -> Self {
        Self { max_width: 1920, max_height: 1080, fps: 60, bitrate_mbps: 12, audio: true }
    }
}

pub struct EncryptedStream {
    tx_cipher: ChaCha20Poly1305,
    rx_cipher: ChaCha20Poly1305,
    tx_seq: u64,
    rx_seq: u64,
}

impl EncryptedStream {
    fn from_shared(shared: &[u8; 32], challenge: &[u8; 32], is_host: bool) -> Self {
        let mut h_c2h = Sha256::new();
        h_c2h.update(b"LPTR-C2H-v1");
        h_c2h.update(shared);
        h_c2h.update(challenge);
        let c2h: [u8; 32] = h_c2h.finalize().into();

        let mut h_h2c = Sha256::new();
        h_h2c.update(b"LPTR-H2C-v1");
        h_h2c.update(shared);
        h_h2c.update(challenge);
        let h2c: [u8; 32] = h_h2c.finalize().into();

        let (tx_k, rx_k) = if is_host { (h2c, c2h) } else { (c2h, h2c) };
        Self {
            tx_cipher: ChaCha20Poly1305::new(Key::from_slice(&tx_k)),
            rx_cipher: ChaCha20Poly1305::new(Key::from_slice(&rx_k)),
            tx_seq: 0,
            rx_seq: 0,
        }
    }

    pub fn encrypt_record(&mut self, plaintext: &[u8]) -> io::Result<Vec<u8>> {
        let mut nonce_bytes = [0u8; 12];
        nonce_bytes[4..12].copy_from_slice(&self.tx_seq.to_be_bytes());
        self.tx_seq = self.tx_seq.wrapping_add(1);
        let ct = self
            .tx_cipher
            .encrypt(Nonce::from_slice(&nonce_bytes), plaintext)
            .map_err(|_| io::Error::other("encryption failed"))?;
        let mut out = Vec::with_capacity(4 + ct.len());
        out.extend_from_slice(&(ct.len() as u32).to_be_bytes());
        out.extend_from_slice(&ct);
        Ok(out)
    }

    pub fn write_encrypted(&mut self, w: &mut impl Write, plaintext: &[u8]) -> io::Result<()> {
        let rec = self.encrypt_record(plaintext)?;
        w.write_all(&rec)?;
        Ok(())
    }

    pub fn read_encrypted(&mut self, r: &mut impl Read) -> io::Result<Vec<u8>> {
        let mut len_buf = [0u8; 4];
        r.read_exact(&mut len_buf)?;
        let len = u32::from_be_bytes(len_buf) as usize;
        if len < 16 || len > MAX_RECORD_BYTES {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid encrypted record length"));
        }
        let mut ct = vec![0u8; len];
        r.read_exact(&mut ct)?;
        let mut nonce_bytes = [0u8; 12];
        nonce_bytes[4..12].copy_from_slice(&self.rx_seq.to_be_bytes());
        self.rx_seq = self.rx_seq.wrapping_add(1);
        self.rx_cipher
            .decrypt(Nonce::from_slice(&nonce_bytes), ct.as_slice())
            .map_err(|_| io::Error::new(io::ErrorKind::PermissionDenied, "decryption / authentication failed"))
    }
}

fn password_proof(shared: &[u8; 32], challenge: &[u8; 32], password: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"LPTR-AUTH-v1");
    h.update(shared);
    h.update(challenge);
    h.update(password.as_bytes());
    h.finalize().into()
}

fn ct_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

pub fn host_handshake(
    rw: &mut (impl Read + Write),
    expected_password: &str,
) -> io::Result<(EncryptedStream, SessionPrefs)> {
    let mut rng = rand::thread_rng();
    let secret = StaticSecret::random_from_rng(&mut rng);
    let pub_key = PublicKey::from(&secret);
    let mut challenge = [0u8; 32];
    rng.fill_bytes(&mut challenge);

    let mut greeting = [0u8; 69];
    greeting[0..4].copy_from_slice(&MAGIC);
    greeting[4] = VERSION;
    greeting[5..37].copy_from_slice(pub_key.as_bytes());
    greeting[37..69].copy_from_slice(&challenge);
    rw.write_all(&greeting)?;
    rw.flush()?;

    let mut resp = [0u8; 71];
    rw.read_exact(&mut resp)?;
    let mut client_pub = [0u8; 32];
    client_pub.copy_from_slice(&resp[0..32]);
    let mut proof = [0u8; 32];
    proof.copy_from_slice(&resp[32..64]);

    let shared = secret.diffie_hellman(&PublicKey::from(client_pub)).to_bytes();
    let want = password_proof(&shared, &challenge, expected_password);
    if !ct_eq(&proof, &want) {
        let _ = rw.write_all(&[0u8]);
        let _ = rw.flush();
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Wrong access password"));
    }

    let prefs = SessionPrefs {
        max_width: u16::from_be_bytes([resp[64], resp[65]]),
        max_height: u16::from_be_bytes([resp[66], resp[67]]),
        fps: resp[68].clamp(30, 120),
        bitrate_mbps: resp[69].clamp(2, 35),
        audio: resp[70] != 0,
    };

    rw.write_all(&[1u8])?;
    rw.flush()?;
    Ok((EncryptedStream::from_shared(&shared, &challenge, true), prefs))
}

pub fn client_handshake(
    rw: &mut (impl Read + Write),
    password: &str,
    prefs: SessionPrefs,
) -> io::Result<EncryptedStream> {
    let mut greeting = [0u8; 69];
    rw.read_exact(&mut greeting)?;
    if greeting[0..4] != MAGIC {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Not a LevPCTR host"));
    }
    if greeting[4] != VERSION {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Protocol version mismatch"));
    }
    let mut host_pub = [0u8; 32];
    host_pub.copy_from_slice(&greeting[5..37]);
    let mut challenge = [0u8; 32];
    challenge.copy_from_slice(&greeting[37..69]);

    let mut rng = rand::thread_rng();
    let secret = StaticSecret::random_from_rng(&mut rng);
    let client_pub = PublicKey::from(&secret);
    let shared = secret.diffie_hellman(&PublicKey::from(host_pub)).to_bytes();
    let proof = password_proof(&shared, &challenge, password);

    let mut resp = [0u8; 71];
    resp[0..32].copy_from_slice(client_pub.as_bytes());
    resp[32..64].copy_from_slice(&proof);
    resp[64..66].copy_from_slice(&prefs.max_width.to_be_bytes());
    resp[66..68].copy_from_slice(&prefs.max_height.to_be_bytes());
    resp[68] = prefs.fps;
    resp[69] = prefs.bitrate_mbps;
    resp[70] = u8::from(prefs.audio);
    rw.write_all(&resp)?;
    rw.flush()?;

    let mut status = [0u8; 1];
    rw.read_exact(&mut status)?;
    if status[0] != 1 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Wrong password — access denied"));
    }
    Ok(EncryptedStream::from_shared(&shared, &challenge, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};

    #[test]
    fn x25519_chacha20_handshake_and_password_verification() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let h = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let (mut enc, prefs) = host_handshake(&mut s, "SECRET12").unwrap();
            assert_eq!(prefs.fps, 60);
            let msg = enc.read_encrypted(&mut s).unwrap();
            assert_eq!(msg, b"hello home pc");
            enc.write_encrypted(&mut s, b"welcome from home").unwrap();
        });

        let mut c = TcpStream::connect(addr).unwrap();
        let mut enc = client_handshake(&mut c, "SECRET12", SessionPrefs::default()).unwrap();
        enc.write_encrypted(&mut c, b"hello home pc").unwrap();
        let reply = enc.read_encrypted(&mut c).unwrap();
        assert_eq!(reply, b"welcome from home");
        h.join().unwrap();
    }

    #[test]
    fn rejects_wrong_password() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let h = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            assert!(host_handshake(&mut s, "RIGHTPW").is_err());
        });
        let mut c = TcpStream::connect(addr).unwrap();
        assert!(client_handshake(&mut c, "WRONGPW", SessionPrefs::default()).is_err());
        h.join().unwrap();
    }
}
