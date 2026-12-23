use super::*;
use crate::{decide, github, manifest::*};
use nh_core::version::V;
use std::path::PathBuf;

async fn serve(answer: Answer) -> (FakeSource, Client) {
    let s = FakeSource::start(None, move |_| answer.clone()).await;
    let c = Client::relay(format!("{}/", s.url));
    (s, c)
}

fn dst() -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("helper.new.exe");
    (d, p)
}

#[test]
fn github_urls() {
    let url = "https://github.com/tomtomat0/newhelp/releases/latest/download/";
    assert_eq!(github(HELPER).manifest_url, format!("{url}helper-manifest.json"));
    assert_eq!(github(SUPPORTER).manifest_url, format!("{url}supporter-manifest.json"));
    assert_eq!(github(HELPER_LINUX).manifest_url, format!("{url}helper-linux-manifest.json"));
    assert_eq!(github(SUPPORTER_LINUX).manifest_url, format!("{url}supporter-linux-manifest.json"));
}

#[tokio::test]
async fn manifest_size_and_status() {
    let r = Relay::new().await;
    r.set(b"hello".to_vec(), b"");
    assert_eq!(r.client().manifest().await.unwrap(), b"hello");
    r.set(vec![b'x'; MAX_MANIFEST], b"");
    assert_eq!(r.client().manifest().await.unwrap().len(), MAX_MANIFEST);
    r.set(vec![b'x'; MAX_MANIFEST + 1], b"");
    assert!(r.client().manifest().await.is_err());
    for (status, up) in [(200, true), (404, true), (403, false), (407, false), (502, false), (503, false)] {
        r.status(status);
        r.set(b"x".to_vec(), b"");
        assert_eq!(r.client().reachable().await.is_ok(), up, "{status}");
        assert_eq!(r.client().manifest().await.is_ok(), status == 200, "{status}");
    }
    assert!(Client::relay("http://127.0.0.1:1").reachable().await.is_err());
    assert!(Client::default().reachable().await.is_err());
}

#[tokio::test]
async fn downloads() {
    let body = [&b"MZ"[..], &[b'z'; 5000]].concat();
    let m = manifest_for("1.0.0", &body);
    let (_d, p) = dst();
    let (_s, c) = serve(Answer::ok(body.clone())).await;
    c.download(&m, &p).await.unwrap();
    assert_eq!(std::fs::read(&p).unwrap(), body);
    // An existing file is never opened, overwritten or removed.
    std::fs::write(&p, "old").unwrap();
    assert!(c.download(&m, &p).await.is_err());
    assert_eq!(std::fs::read(&p).unwrap(), b"old");
    std::fs::remove_file(&p).unwrap();

    let mut fake = body.clone();
    fake[100] = b'y';
    let chunked = |b: &[u8]| {
        Answer(
            200,
            "Transfer-Encoding: chunked\r\nX-No-Content-Length: 1\r\n".into(),
            [format!("{:x}\r\n", b.len()).as_bytes(), b, b"\r\n0\r\n\r\n"].concat(),
        )
    };
    for (name, a) in [
        ("another file", Answer::ok(fake)),
        ("too large", Answer::ok(vec![b'a'; 1 << 20])),
        ("too large, length not said", chunked(&vec![b'a'; 1 << 20])),
        ("cut off", Answer(200, "Content-Length: 5002\r\n".into(), body[..100].to_vec())),
        ("too short", Answer::ok(&body[..100])),
        ("too short, length not said", chunked(&body[..100])),
        ("not there", Answer::status(404)),
    ] {
        let (_s, c) = serve(a).await;
        assert!(c.download(&m, &p).await.is_err(), "{name}");
        assert!(!p.exists(), "{name}: file left");
    }
    let (_s, c) = serve(chunked(&body)).await;
    c.download(&m, &p).await.unwrap();
}

/// A download that is given up leaves no file.
#[tokio::test]
async fn dropped_download() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let c = Client::relay(format!("http://{}", l.local_addr().unwrap()));
    let (_d, p) = dst();
    let m = manifest_for("1.0.0", &[7; 1000]);
    let serve = async {
        let mut s = l.accept().await.unwrap().0;
        let _ = s.read(&mut [0; 4096]).await;
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\nstart").await.unwrap();
        while !p.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        r = c.download(&m, &p) => panic!("ended: {r:?}"),
        () = serve => {}
    }
    assert!(!p.exists());
}

#[tokio::test]
async fn https_only() {
    let (tls, http) = tls();
    let relay = Relay::new().await;
    relay.set(vec![], b"body");
    let plain = format!("{}/v1/update/helper.exe", relay.source.url);
    let to = plain.clone();
    let s = FakeSource::start(Some(tls), move |path| match path {
        "/file" => Answer::ok("body"),
        "/loop" => Answer(302, "Location: /loop\r\n".into(), vec![]),
        "/there" => Answer(302, "Location: /file\r\n".into(), vec![]),
        _ => Answer(302, format!("Location: {to}\r\n"), vec![]),
    })
    .await;
    let c = Client { http: Some(http), ..Default::default() };
    let (_d, p) = dst();
    for (url, ok) in [
        (plain, false),
        (format!("{}/down", s.url), false),
        (format!("{}/loop", s.url), false),
        (format!("{}/there", s.url), true),
    ] {
        let m = Manifest { url: url.clone(), ..manifest_for("1.0.0", b"body") };
        assert_eq!(c.download(&m, &p).await.is_ok(), ok, "{url}");
        assert_eq!(p.exists(), ok, "{url}");
    }
    assert_eq!(relay.downloads(), 0, "asked over http");
    // A server with a certificate nobody vouches for.
    let _ = std::fs::remove_file(&p);
    let m = Manifest { url: format!("{}/file", s.url), ..manifest_for("1.0.0", b"body") };
    assert!(Client::default().download(&m, &p).await.is_err());
}

#[test]
fn decides() {
    let cur = V { major: 1, minor: 2, patch: 0 };
    for (name, version, skip, want) in [
        ("older", "1.1.9", "", false),
        ("equal", "1.2.0", "", false),
        ("newer", "1.2.1", "", true),
        ("newer, older skip", "1.3.0", "1.2.5", true),
        ("skipped", "1.3.0", "1.3.0", false),
        ("skipped, other spelling", "1.3.0", "1.03.0", false),
        ("newer than skipped", "1.4.0", "1.3.0", true),
        ("newer than current, older than skip", "1.3.0", "1.4.0", false),
        ("invalid skip is no skip", "1.3.0", "junk", true),
        ("bad manifest version", "x", "", false),
    ] {
        assert_eq!(decide(&Manifest { version: version.into(), ..Default::default() }, cur, skip), want, "{name}");
    }
}
