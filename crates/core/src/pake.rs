//! The password-authenticated key exchange behind the pairing code: SPAKE2
//! over the curve SIEC255 (y² = x³ + 19), message- and key-compatible with
//! github.com/schollz/pake/v3, which every earlier NewHelp uses.
//!
//! The arithmetic is not constant time, as in that library. What it protects
//! is a one-time 4-digit secret that dies with the first wrong guess, against
//! someone who would have to time a single exchange over a network.

use num_bigint::BigUint;
use rand::RngCore;
use serde::Deserialize;
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

#[derive(Debug, thiserror::Error)]
#[error("pake: {0}")]
pub struct PakeError(&'static str);

/// Which party this is: A (the helper) speaks first, B answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Party {
    A = 0,
    B = 1,
}

/// An affine point; `None` is the point at infinity.
type Point = Option<(BigUint, BigUint)>;

struct Curve {
    p: BigUint,
    g: Point,
    u: Point,
    v: Point,
}

static CURVE: LazyLock<Curve> = LazyLock::new(|| {
    let n = |s: &str| s.parse::<BigUint>().expect("a decimal constant");
    Curve {
        p: n("28948022309329048855892746252183396360603931420023084536990047309120118726721"),
        g: Some((n("5"), n("12"))),
        u: Some((
            n("793136080485469241208656611513609866400481671853"),
            n("18458907634222644275952014841865282643645472623913459400556233196838128612339"),
        )),
        v: Some((
            n("1086685267857089638167386722555472967068468061489"),
            n("19593504966619549205903364028255899745298716108914514072669075231742699650911"),
        )),
    }
});

impl Curve {
    fn contains(&self, x: &BigUint, y: &BigUint) -> bool {
        x < &self.p && y < &self.p && (y * y) % &self.p == (x * x * x + 19u32) % &self.p
    }

    /// a - b mod p, for a, b < p.
    fn sub(&self, a: &BigUint, b: &BigUint) -> BigUint {
        (a + &self.p - b) % &self.p
    }

    fn neg(&self, a: &Point) -> Point {
        a.as_ref().map(|(x, y)| (x.clone(), (&self.p - y) % &self.p))
    }

    fn add(&self, a: &Point, b: &Point) -> Point {
        let (Some((x1, y1)), Some((x2, y2))) = (a, b) else {
            return a.clone().or_else(|| b.clone());
        };
        let (num, den) = if x1 != x2 {
            (self.sub(y2, y1), self.sub(x2, x1))
        } else if y1 == y2 {
            (x1 * x1 * 3u32, y1 * 2u32)
        } else {
            return None; // a = -b
        };
        // No inverse only for y = 0: a point of order 2, whose double is infinity.
        let lambda = num * (den % &self.p).modinv(&self.p)? % &self.p;
        let x3 = self.sub(&self.sub(&(&lambda * &lambda % &self.p), x1), x2);
        let y3 = self.sub(&(&lambda * self.sub(x1, &x3) % &self.p), y1);
        Some((x3, y3))
    }

    /// k·a, k in big-endian form.
    fn mul(&self, a: &Point, k: &[u8]) -> Point {
        let mut r = None;
        for byte in k {
            for bit in (0..8).rev() {
                r = self.add(&r, &r);
                if byte >> bit & 1 == 1 {
                    r = self.add(&r, a);
                }
            }
        }
        r
    }
}

/// One side of the exchange. A: [`Pake::new`], send [`Pake::message`], then
/// [`Pake::finish`] with B's message. B: [`Pake::new`], [`Pake::finish`] with
/// A's message, which returns the key and B's own message to send.
pub struct Pake {
    party: Party,
    pw: Vec<u8>,
    secret: [u8; 32],
    own: Point, // X for A, Y for B
}

/// The peer's public values. The JSON has many more fields, all unused.
#[derive(Deserialize)]
struct Wire<'a> {
    #[serde(rename = "Role", default)]
    role: i64,
    #[serde(rename = "Xᵤ", borrow, default)]
    xu: Option<&'a RawValue>,
    #[serde(rename = "Xᵥ", borrow, default)]
    xv: Option<&'a RawValue>,
    #[serde(rename = "Yᵤ", borrow, default)]
    yu: Option<&'a RawValue>,
    #[serde(rename = "Yᵥ", borrow, default)]
    yv: Option<&'a RawValue>,
}

fn coordinate(v: Option<&RawValue>) -> Option<BigUint> {
    let s = v?.get();
    (!s.is_empty() && s.len() <= 80 && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().ok())?
}

impl Pake {
    pub fn new(party: Party, pw: &[u8]) -> Pake {
        let c = &*CURVE;
        let mut secret = [0u8; 32];
        rand::rng().fill_bytes(&mut secret);
        // A blinds its share with pw·U, B with pw·V.
        let blind = c.mul(if party == Party::A { &c.u } else { &c.v }, pw);
        let own = c.add(&blind, &c.mul(&c.g, &secret));
        Pake { party, pw: pw.to_vec(), secret, own }
    }

    /// This side's message.
    pub fn message(&self) -> Vec<u8> {
        let c = &*CURVE;
        let pair = |p: &Point| match p {
            Some((x, y)) => (x.to_string(), y.to_string()),
            None => ("0".into(), "0".into()),
        };
        let ((uu, uv), (vu, vv), (ou, ov)) = (pair(&c.u), pair(&c.v), pair(&self.own));
        let share = if self.party == Party::A { 'X' } else { 'Y' };
        format!(
            r#"{{"Role":{},"Uᵤ":{uu},"Uᵥ":{uv},"Vᵤ":{vu},"Vᵥ":{vv},"{share}ᵤ":{ou},"{share}ᵥ":{ov}}}"#,
            self.party as u8
        )
        .into_bytes()
    }

    /// Reads the peer's message and returns the session key.
    pub fn finish(&self, peer: &[u8]) -> Result<[u8; 32], PakeError> {
        let c = &*CURVE;
        let w: Wire = serde_json::from_slice(peer).map_err(|_| PakeError("bad message"))?;
        if w.role == self.party as i64 {
            return Err(PakeError("the peer has the same role"));
        }
        let (u, v) = if self.party == Party::A { (w.yu, w.yv) } else { (w.xu, w.xv) };
        let (Some(x), Some(y)) = (coordinate(u), coordinate(v)) else {
            return Err(PakeError("the peer's share is missing"));
        };
        if !c.contains(&x, &y) {
            return Err(PakeError("the peer's share is not on the curve"));
        }
        let theirs: Point = Some((x, y));
        let blind = c.mul(if self.party == Party::A { &c.v } else { &c.u }, &self.pw);
        let z = c.mul(&c.add(&theirs, &c.neg(&blind)), &self.secret);
        let (x_share, y_share) = if self.party == Party::A { (&self.own, &theirs) } else { (&theirs, &self.own) };

        let mut h = Sha256::new();
        h.update(&self.pw);
        // Infinity (None) is (0, 0) there, and zero has no bytes.
        for (x, y) in [x_share, y_share, &z].into_iter().flatten() {
            h.update(x.to_bytes_be());
            h.update(y.to_bytes_be());
        }
        Ok(h.finalize().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_password_same_key() {
        let (a, b) = (Pake::new(Party::A, b"1355"), Pake::new(Party::B, b"1355"));
        assert_eq!(a.finish(&b.message()).unwrap(), b.finish(&a.message()).unwrap());
        let c = Pake::new(Party::B, b"1356");
        assert_ne!(a.finish(&c.message()).unwrap(), c.finish(&a.message()).unwrap());
    }

    #[test]
    fn refuses_bad_shares() {
        let b = Pake::new(Party::B, b"1");
        for bad in [
            &b"null"[..],
            b"{}",
            br#"{"Role":0}"#,
            r#"{"Role":0,"Xᵤ":5,"Xᵥ":13}"#.as_bytes(),
            r#"{"Role":0,"Xᵤ":0,"Xᵥ":0}"#.as_bytes(),
            r#"{"Role":0,"Xᵤ":-5,"Xᵥ":12}"#.as_bytes(),
            r#"{"Role":1,"Xᵤ":5,"Xᵥ":12}"#.as_bytes(),
        ] {
            assert!(b.finish(bad).is_err(), "{}", String::from_utf8_lossy(bad));
        }
        assert!(b.finish(r#"{"Role":0,"Xᵤ":5,"Xᵥ":12}"#.as_bytes()).is_ok());
    }

    #[test]
    fn constants_are_on_the_curve() {
        for (x, y) in [&CURVE.g, &CURVE.u, &CURVE.v].into_iter().flatten() {
            assert!(CURVE.contains(x, y));
        }
        // The group order times the base point is infinity.
        let n: BigUint =
            "28948022309329048855892746252183396360263649053102146073526672701688283398081".parse().unwrap();
        assert_eq!(CURVE.mul(&CURVE.g, &n.to_bytes_be()), None);
    }
}
