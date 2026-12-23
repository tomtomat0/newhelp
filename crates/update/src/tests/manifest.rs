use super::*;
use crate::manifest::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::Signer;
use serde_json::{json, Value};

fn good() -> Manifest {
    Manifest {
        product: HELPER.into(),
        version: "1.4.0".into(),
        sha256: "ab".repeat(32),
        size: 1234,
        url: "/v1/update/helper.exe".into(),
    }
}

#[test]
fn sign_verify() {
    let (public, key) = new_key();
    let b = sign(&good(), &key).unwrap();
    assert_eq!(verify(&b, &public, HELPER).unwrap(), good());
    // The signed bytes are the documented JSON.
    let env: Value = serde_json::from_slice(&b).unwrap();
    let p = STANDARD.decode(env["payload"].as_str().unwrap()).unwrap();
    let want = format!(
        r#"{{"product":"helper-windows-amd64","version":"1.4.0","sha256":"{}","size":1234,"url":"/v1/update/helper.exe"}}"#,
        "ab".repeat(32)
    );
    assert_eq!(String::from_utf8(p).unwrap(), want);
    assert!(sign(&Manifest::default(), &key).is_err());
}

/// A manifest for one program never updates the other.
#[test]
fn products() {
    let (public, key) = new_key();
    let helper = sign(&good(), &key).unwrap();
    let supporter = sign(&Manifest { product: SUPPORTER.into(), ..good() }, &key).unwrap();
    assert!(verify(&supporter, &public, HELPER).is_err());
    assert!(verify(&helper, &public, SUPPORTER).is_err());
    assert!(verify(&supporter, &public, SUPPORTER).is_ok());
    // Nor one for one system the other's.
    for product in [HELPER_LINUX, SUPPORTER_LINUX] {
        let linux = sign(&Manifest { product: product.into(), ..good() }, &key).unwrap();
        for other in [HELPER, SUPPORTER, HELPER_LINUX, SUPPORTER_LINUX] {
            assert_eq!(verify(&linux, &public, other).is_ok(), other == product);
        }
    }
    assert!([HELPER, HELPER_LINUX].contains(&HELPER_HERE) && [SUPPORTER, SUPPORTER_LINUX].contains(&SUPPORTER_HERE));
    assert!(sign(&Manifest { product: "other".into(), ..good() }, &key).is_err());
}

#[test]
fn bad_signatures() {
    let ((public, key), (other, _)) = (new_key(), new_key());
    let good = sign(&good(), &key).unwrap();
    let env: Value = serde_json::from_slice(&good).unwrap();
    let field = |n: &str| STANDARD.decode(env[n].as_str().unwrap()).unwrap();
    let (p, sig) = (field("payload"), field("sig"));
    let enc = |p: &[u8], sig: &[u8]| {
        json!({"payload": STANDARD.encode(p), "sig": STANDARD.encode(sig)}).to_string().into_bytes()
    };
    let mut flipped = p.clone();
    flipped[p.len() / 2] ^= 1;
    for (name, b, public) in [
        ("flipped payload byte", enc(&flipped, &sig), public),
        ("other key", good.clone(), other),
        ("no context", enc(&p, &key.sign(&p).to_bytes()), public),
        ("truncated sig", enc(&p, &sig[..63]), public),
        ("empty sig", enc(&p, &[]), public),
        ("bad base64", br#"{"payload":"!!","sig":"AA=="}"#.to_vec(), public),
    ] {
        assert!(verify(&b, &public, HELPER).unwrap_err().is_bad_signature(), "{name}");
    }
    assert!(verify(&good, &public, HELPER).is_ok());
}

#[test]
fn rules() {
    let (public, key) = new_key();
    let with = |k: &str, v: Value| {
        let mut m = serde_json::to_value(good()).unwrap();
        m[k] = v;
        m.to_string()
    };
    let check = |p: &str| verify(&seal(p.as_bytes(), &key), &public, HELPER);
    for ok in [
        with("url", json!("https://example.com/helper.exe")),
        with("url", json!("HTTPS://example.com:8443/a/../helper.exe?x=1")),
        with("size", json!(MAX_SIZE)),
        with("extra", json!("x")),
    ] {
        assert!(check(&ok).is_ok(), "{ok}");
    }
    let mut bad: Vec<String> = [
        ("product", json!("helper-linux")),
        ("version", json!("1.4")),
        ("version", json!("v1.4.0")),
        ("sha256", json!("AB".repeat(32))),
        ("sha256", json!("ab".repeat(31))),
        ("sha256", json!("zz".repeat(32))),
        ("size", json!(0)),
        ("size", json!(-1)),
        ("size", json!(MAX_SIZE + 1)),
    ]
    .into_iter()
    .map(|(k, v)| with(k, v))
    .collect();
    for url in [
        "http://example.com/helper.exe",
        "https://",
        "https:///helper.exe",
        "https:\\\\example.com",
        "https:/example.com",
        "https://exa mple.com",
        "https://?x",
        "/v1/update/../x",
        "/v1/update/.",
        "/v1/update/",
        "/v1/update/a/b.exe",
        "/v1/update/ä",
        "/other/helper.exe",
        "",
    ] {
        bad.push(with("url", json!(url)));
    }
    bad.push("nope".into());
    bad.push(with("pad", json!("x".repeat(MAX_MANIFEST))));
    for p in bad {
        assert!(!check(&p).expect_err(&p).is_bad_signature(), "{p}");
    }
}

#[test]
fn keys() {
    let (public, key) = new_key();
    let enc = |b: &[u8]| STANDARD.encode(b);
    assert_eq!(parse_public_key(&enc(public.as_bytes())).unwrap(), public);
    assert_eq!(parse_private_key(&enc(key.as_bytes())).unwrap(), key);
    let unpadded = enc(public.as_bytes()).trim_end_matches('=').to_string();
    for s in ["", "!!!", &enc(&[0; 31]), &enc(&[0; 33]), &unpadded, &format!("{}\n", enc(&[0; 32]))] {
        assert!(parse_public_key(s).is_err() && parse_private_key(s).is_err(), "{s:?}");
    }
}
