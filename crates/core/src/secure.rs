//! The end-to-end encrypted channel between helper and supporter over an
//! untrusted relay or network.
//!
//! The two sides run a PAKE keyed by the short secret from the pairing code,
//! so whoever forwards the messages learns nothing that lets them test guesses
//! offline, and gets one online guess per session. Each side then proves it
//! holds the same session key with an HMAC, and traffic is sealed with
//! ChaCha20-Poly1305 under a separate key per direction.
//!
//! [`pinned_handshake`] is the alternative for permanent access: both sides
//! already hold each other's Ed25519 public key from an earlier pairing and
//! authenticate an ephemeral X25519 exchange with signatures. Both handshakes
//! end in the same [`Channel`].

use crate::{
    pake::{Pake, PakeError, Party},
    transport::{ConnError, DynConn},
};
use chacha20poly1305::{aead::Aead, ChaCha20Poly1305, KeyInit};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use rand::RngCore;
use sha2::{Digest, Sha256};
use std::sync::Mutex as StdMutex;
use tokio::sync::Mutex;
use x25519_dalek::{PublicKey as XPublic, StaticSecret};

/// Which end of the session this side is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Helper,
    Supporter,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Role::Helper => "helper",
            Role::Supporter => "supporter",
        }
    }
    fn peer(self) -> Role {
        match self {
            Role::Helper => Role::Supporter,
            Role::Supporter => Role::Helper,
        }
    }
}

/// The largest message [`Channel::send`] accepts.
pub const MAX_PLAINTEXT: usize = 4 << 20;

const MAX_HANDSHAKE_MSG: usize = 4096;
const NONCE: usize = 12;
const TAG: usize = 16;

#[derive(Debug, thiserror::Error)]
pub enum SecureError {
    /// The peer used a different secret (or someone interfered with the
    /// handshake).
    #[error("wrong code")]
    WrongCode,
    /// The other side did not prove the pinned key.
    #[error("the other side's key does not match the pairing")]
    PeerKey,
    #[error("secure: message too large")]
    TooLarge,
    #[error("secure: {0}")]
    Protocol(&'static str),
    #[error("secure: {0}")]
    Pake(#[from] PakeError),
    #[error("{0}")]
    Conn(#[from] ConnError),
    /// The channel failed or was closed before.
    #[error("secure: channel closed")]
    Dead,
}

struct Half {
    aead: ChaCha20Poly1305,
    ctr: u64,
}

impl Half {
    /// The next nonce, a 96-bit big-endian counter.
    fn nonce(&self) -> [u8; NONCE] {
        let mut n = [0; NONCE];
        n[NONCE - 8..].copy_from_slice(&self.ctr.to_be_bytes());
        n
    }
}

/// An authenticated, encrypted message channel. Sending and receiving may
/// happen at the same time. After a failure (authentication, counter, or
/// transport) the channel is dead: the connection is closed and every later
/// call fails. Dropping a `recv` loses nothing; dropping a `send` kills the
/// channel, since the peer may or may not have the frame.
pub struct Channel {
    conn: DynConn,
    dead: StdMutex<bool>,
    send: Mutex<Half>,
    recv: Mutex<Half>,
}

impl std::fmt::Debug for Channel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Channel")
    }
}

/// Runs the PAKE over `conn` with the given secret. A secret mismatch is
/// [`SecureError::WrongCode`] on both sides. On an error the caller closes
/// `conn`; the caller also bounds the time.
pub async fn handshake(conn: DynConn, role: Role, secret: &str) -> Result<Channel, SecureError> {
    // Some milliseconds of arithmetic: not on the async threads.
    let failed = |_| SecureError::Protocol("handshake aborted");
    let pw = secret.as_bytes().to_vec();
    let party = if role == Role::Helper { Party::A } else { Party::B };
    let (pake, msg) = tokio::task::spawn_blocking(move || {
        let p = Pake::new(party, &pw);
        let m = p.message();
        (p, m)
    })
    .await
    .map_err(failed)?;

    // The helper speaks first.
    if role == Role::Helper {
        conn.write(&msg).await?;
    }
    let peer = read_handshake(&conn).await?;
    let key = tokio::task::spawn_blocking(move || pake.finish(&peer)).await.map_err(failed)??;
    if role == Role::Supporter {
        conn.write(&msg).await?;
    }

    // Key confirmation, only once the PAKE exchange is complete.
    conn.write(&confirm_mac(&key, role).finalize().into_bytes()).await?;
    let got = read_handshake(&conn).await?;
    if confirm_mac(&key, role.peer()).verify_slice(&got).is_err() {
        return Err(SecureError::WrongCode);
    }
    Ok(new_channel(conn, role, &key, None))
}

fn confirm_mac(key: &[u8], role: Role) -> Hmac<Sha256> {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("any key length");
    m.update(b"nh-confirm-");
    m.update(role.name().as_bytes());
    m
}

async fn read_handshake(conn: &DynConn) -> Result<Vec<u8>, SecureError> {
    let b = conn.read().await?;
    if b.len() > MAX_HANDSHAKE_MSG {
        return Err(SecureError::Protocol("handshake message too large"));
    }
    Ok(b)
}

/// One ChaCha20-Poly1305 key per direction from `secret` with HKDF-SHA256.
fn new_channel(conn: DynConn, role: Role, secret: &[u8], salt: Option<&[u8]>) -> Channel {
    let hk = Hkdf::<Sha256>::new(salt, secret);
    let half = |info: &[u8]| {
        let mut k = [0u8; 32];
        hk.expand(info, &mut k).expect("32 bytes");
        Half { aead: ChaCha20Poly1305::new(&k.into()), ctr: 0 }
    };
    let (h2s, s2h) = (half(b"nh helper->supporter"), half(b"nh supporter->helper"));
    let (send, recv) = if role == Role::Helper { (h2s, s2h) } else { (s2h, h2s) };
    Channel { conn, dead: StdMutex::new(false), send: Mutex::new(send), recv: Mutex::new(recv) }
}

/// Marks the channel dead unless disarmed: a send that is dropped half way.
struct KillOnDrop<'a>(&'a Channel, bool);

impl Drop for KillOnDrop<'_> {
    fn drop(&mut self) {
        if self.1 {
            *self.0.dead.lock().unwrap() = true;
        }
    }
}

impl Channel {
    /// Encrypts and writes one message. Frames are nonce ‖ ciphertext.
    pub async fn send(&self, plaintext: &[u8]) -> Result<(), SecureError> {
        if plaintext.len() > MAX_PLAINTEXT {
            return Err(SecureError::TooLarge);
        }
        let mut half = self.send.lock().await;
        self.alive()?;
        if half.ctr == u64::MAX {
            return self.fail(SecureError::Protocol("send counter exhausted")).await;
        }
        let nonce = half.nonce();
        let sealed =
            half.aead.encrypt(&nonce.into(), plaintext).map_err(|_| SecureError::Protocol("encryption failed"))?;
        let frame = [&nonce[..], &sealed].concat();
        let mut guard = KillOnDrop(self, true);
        half.ctr += 1;
        let r = self.conn.write(&frame).await;
        guard.1 = false;
        drop(guard);
        match r {
            Ok(()) => Ok(()),
            Err(e) => self.fail(e.into()).await,
        }
    }

    /// Reads and decrypts one message.
    pub async fn recv(&self) -> Result<Vec<u8>, SecureError> {
        let mut half = self.recv.lock().await;
        self.alive()?;
        let frame = match self.conn.read().await {
            Ok(f) => f,
            Err(e) => return self.fail(e.into()).await,
        };
        if frame.len() < NONCE + TAG || frame.len() > NONCE + MAX_PLAINTEXT + TAG {
            return self.fail(SecureError::Protocol("bad frame length")).await;
        }
        let nonce = half.nonce();
        if half.ctr == u64::MAX || frame[..NONCE] != nonce {
            return self.fail(SecureError::Protocol("unexpected frame counter")).await;
        }
        match half.aead.decrypt(&nonce.into(), &frame[NONCE..]) {
            Ok(pt) => {
                half.ctr += 1;
                Ok(pt)
            }
            Err(_) => self.fail(SecureError::Protocol("frame authentication failed")).await,
        }
    }

    /// Closes the channel and the connection.
    pub async fn close(&self) {
        *self.dead.lock().unwrap() = true;
        self.conn.close().await;
    }

    fn alive(&self) -> Result<(), SecureError> {
        if *self.dead.lock().unwrap() {
            return Err(SecureError::Dead);
        }
        Ok(())
    }

    /// Marks the channel dead, closes the connection in the background (it
    /// may wait for the peer) and returns `e`.
    async fn fail<T>(&self, e: SecureError) -> Result<T, SecureError> {
        *self.dead.lock().unwrap() = true;
        let conn = self.conn.clone();
        tokio::spawn(async move { conn.close().await });
        Err(e)
    }
}

// Pinned-key handshake (permanent access). The device (Helper) and the
// supporter each know the other's Ed25519 public key from the pairing, and the
// supporter knows the device ID. Messages:
//
//	M1 supporter->device  37 B:  "NHP1" | 0x01 | eS[32]                  (X25519 ephemeral)
//	M2 device->supporter 101 B:  "NHP1" | 0x02 | eD[32] | sigD[64]
//	M3 supporter->device  69 B:  "NHP1" | 0x03 | sigS[64]
//
//	TH   = SHA-256("nh-pinned-v1\0" | deviceID[16] | supporterPub[32] | devicePub[32] | eS | eD)
//	sigD = Ed25519(deviceKey,    "nh-pinned-v1 device\0"    | TH)   checked by the supporter before it sends M3
//	sigS = Ed25519(supporterKey, "nh-pinned-v1 supporter\0" | TH)   checked by the device before it returns
//	keys = HKDF-SHA256(secret = X25519(own e, peer e), salt = TH, info per direction, 32 B)
//
// Each side puts its pinned view of both public keys into TH, so someone in
// the middle that substitutes keys, replays an old M2, reflects a signature,
// or talks to a device under another ID makes a signature fail with PeerKey.

const MAGIC: &[u8; 4] = b"NHP1";
const DEVICE_LABEL: &[u8] = b"nh-pinned-v1 device\0";
const SUPPORTER_LABEL: &[u8] = b"nh-pinned-v1 supporter\0";
const BAD: SecureError = SecureError::Protocol("bad handshake message");

/// Authenticates with pinned Ed25519 keys. The device is [`Role::Helper`];
/// `own` is this side's private key, `peer` the pinned public key of the other
/// side. On an error the caller closes `conn`; it also bounds the time.
pub async fn pinned_handshake(
    conn: DynConn,
    role: Role,
    device_id: [u8; 16],
    own: &SigningKey,
    peer: &VerifyingKey,
) -> Result<Channel, SecureError> {
    let mut seed = [0u8; 32];
    rand::rng().fill_bytes(&mut seed);
    let eph = StaticSecret::from(seed);
    let e_own = XPublic::from(&eph).to_bytes();
    let own_pub = own.verifying_key();
    let shared = |e_peer: [u8; 32]| {
        let s = eph.diffie_hellman(&XPublic::from(e_peer));
        // All zero: a low-order peer value.
        if s.was_contributory() {
            Ok(s.to_bytes())
        } else {
            Err(SecureError::PeerKey)
        }
    };
    let transcript = |sup: &VerifyingKey, dev: &VerifyingKey, e_s: &[u8], e_d: &[u8]| -> [u8; 32] {
        let mut h = Sha256::new();
        for part in [&b"nh-pinned-v1\0"[..], &device_id, sup.as_bytes(), dev.as_bytes(), e_s, e_d] {
            h.update(part);
        }
        h.finalize().into()
    };
    let verify = |label: &[u8], th: &[u8], sig: &[u8]| {
        let sig = Signature::from_slice(sig).map_err(|_| BAD)?;
        peer.verify_strict(&[label, th].concat(), &sig).map_err(|_| SecureError::PeerKey)
    };

    match role {
        Role::Supporter => {
            conn.write(&pinned_msg(1, &[&e_own])).await?;
            let m2 = read_pinned(&conn, 2, 96).await?;
            let e_d: [u8; 32] = m2[..32].try_into().expect("32 bytes");
            let secret = shared(e_d)?;
            let th = transcript(&own_pub, peer, &e_own, &e_d);
            verify(DEVICE_LABEL, &th, &m2[32..])?;
            let sig = own.sign(&[SUPPORTER_LABEL, &th].concat());
            conn.write(&pinned_msg(3, &[&sig.to_bytes()])).await?;
            Ok(new_channel(conn, role, &secret, Some(&th)))
        }
        Role::Helper => {
            let e_s: [u8; 32] = read_pinned(&conn, 1, 32).await?.try_into().expect("32 bytes");
            let secret = shared(e_s)?;
            let th = transcript(peer, &own_pub, &e_s, &e_own);
            let sig = own.sign(&[DEVICE_LABEL, &th].concat());
            conn.write(&pinned_msg(2, &[&e_own, &sig.to_bytes()])).await?;
            let sig_s = read_pinned(&conn, 3, 64).await?;
            verify(SUPPORTER_LABEL, &th, &sig_s)?;
            Ok(new_channel(conn, role, &secret, Some(&th)))
        }
    }
}

fn pinned_msg(typ: u8, parts: &[&[u8]]) -> Vec<u8> {
    let mut b = [&MAGIC[..], &[typ]].concat();
    parts.iter().for_each(|p| b.extend_from_slice(p));
    b
}

/// Reads one handshake message and returns its body of exactly `len` bytes.
async fn read_pinned(conn: &DynConn, typ: u8, len: usize) -> Result<Vec<u8>, SecureError> {
    let b = read_handshake(conn).await?;
    if b.len() != 5 + len || &b[..4] != MAGIC || b[4] != typ {
        return Err(BAD);
    }
    Ok(b[5..].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::pipe;

    async fn pair(a: &str, b: &str) -> (Result<Channel, SecureError>, Result<Channel, SecureError>) {
        let (ca, cb) = pipe();
        tokio::join!(handshake(ca, Role::Helper, a), handshake(cb, Role::Supporter, b))
    }

    #[tokio::test]
    async fn right_and_wrong_code() {
        let (h, s) = pair("1355", "1355").await;
        let (h, s) = (h.unwrap(), s.unwrap());
        h.send(b"hello").await.unwrap();
        s.send(b"there").await.unwrap();
        assert_eq!(s.recv().await.unwrap(), b"hello");
        assert_eq!(h.recv().await.unwrap(), b"there");
        h.close().await;
        assert!(s.recv().await.is_err());
        assert!(matches!(s.send(b"x").await, Err(SecureError::Dead)));

        let (h, s) = pair("1355", "1356").await;
        assert!(matches!(h, Err(SecureError::WrongCode)) && matches!(s, Err(SecureError::WrongCode)));
    }

    #[tokio::test]
    async fn tampering_kills_the_channel() {
        let (ca, relay_a) = pipe();
        let (relay_b, cb) = pipe();
        let fwd = tokio::spawn(async move {
            // Forwards the handshake (two messages each way), then repeats one frame.
            for _ in 0..2 {
                relay_b.write(&relay_a.read().await.unwrap()).await.unwrap();
                relay_a.write(&relay_b.read().await.unwrap()).await.unwrap();
            }
            let f = relay_a.read().await.unwrap();
            relay_b.write(&f).await.unwrap();
            relay_b.write(&f).await.unwrap();
            (relay_a, relay_b)
        });
        let (h, s) = tokio::join!(handshake(ca, Role::Helper, "1"), handshake(cb, Role::Supporter, "1"));
        let (h, s) = (h.unwrap(), s.unwrap());
        h.send(b"once").await.unwrap();
        let _keep = fwd.await.unwrap();
        assert_eq!(s.recv().await.unwrap(), b"once");
        assert!(matches!(s.recv().await, Err(SecureError::Protocol(_))));
        assert!(matches!(s.recv().await, Err(SecureError::Dead)));
    }

    #[tokio::test]
    async fn pinned() {
        let key = |b: u8| SigningKey::from_bytes(&[b; 32]);
        let (dev, sup, other) = (key(1), key(2), key(3));
        let run = |dev_id: [u8; 16], dev_peer: VerifyingKey, sup_id: [u8; 16], sup_own: SigningKey| {
            let (dev, dev_pub) = (dev.clone(), dev.verifying_key());
            async move {
                let (ca, cb) = pipe();
                let close = |c: DynConn, r: Result<Channel, SecureError>| async move {
                    if r.is_err() {
                        c.close().await;
                    }
                    r
                };
                tokio::join!(
                    async {
                        close(ca.clone(), pinned_handshake(ca.clone(), Role::Helper, dev_id, &dev, &dev_peer).await)
                            .await
                    },
                    async {
                        close(
                            cb.clone(),
                            pinned_handshake(cb.clone(), Role::Supporter, sup_id, &sup_own, &dev_pub).await,
                        )
                        .await
                    },
                )
            }
        };
        let (d, s) = run([7; 16], sup.verifying_key(), [7; 16], sup.clone()).await;
        let (d, s) = (d.unwrap(), s.unwrap());
        d.send(b"x").await.unwrap();
        assert_eq!(s.recv().await.unwrap(), b"x");
        // Another supporter, or another device ID.
        let (d, s) = run([7; 16], sup.verifying_key(), [7; 16], other).await;
        assert!(d.is_err() && matches!(s, Err(SecureError::PeerKey)));
        let (d, s) = run([7; 16], sup.verifying_key(), [8; 16], sup).await;
        assert!(d.is_err() && matches!(s, Err(SecureError::PeerKey)));
    }
}
