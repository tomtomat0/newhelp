//! Setting up permanent access in a session.

use crate::{devices::DeviceList, error::Error, keys, testing::*, Options, Relay};
use ed25519_dalek::SigningKey;
use nh_core::{
    proto::{self, typ, Envelope, Mode},
    relay_client::Api,
};
use nh_relay::testing::TestRelay;
use serde_json::{json, Value};

/// A PC that answers a request for permanent access with `result`.
fn pairs(result: Value) -> Box<dyn FnMut(&Envelope) -> Answer + Send> {
    let mut answers = helpful();
    Box::new(move |e| match e.typ.as_str() {
        typ::PAIR_REQUEST => Some((typ::PAIR_RESULT, result.clone())),
        _ => answers(e),
    })
}

fn allowed(n: u8) -> Value {
    let key = SigningKey::from_bytes(&[n; 32]).verifying_key().to_bytes().to_vec();
    json!(proto::PairResult { allowed: true, device_id: id(n), device_key: key, screen_away: true })
}

fn id(n: u8) -> String {
    hex::encode([n; 16])
}

fn listed(d: &Desk) -> Vec<(String, String)> {
    DeviceList::new(&d.files).list().unwrap().into_iter().map(|d| (d.name, d.id)).collect()
}

fn with(url: &str, token: &str) -> Options {
    Options { relay: Some(Relay { url: url.into(), token: token.into() }), ..Default::default() }
}

#[tokio::test]
async fn pairing() {
    let (relay, desk) = (TestRelay::start(), Desk::new(Human::new(Mode::Supervised, true)));
    let api = Api::new(&relay.url, &relay.token);
    let (m, _s, mut pc) = desk.session_with(with(&relay.url, &relay.token), pairs(allowed(1))).await;
    let mut feed = m.feed().subscribe();
    let p = m.request_permanent(&go_on(), "s1", " Müller office\u{202e} ", "every night").await.unwrap();
    assert_eq!(
        (p.device.name.as_str(), p.device.id, p.screen_away, p.stale.is_none()),
        ("Müller office", id(1), true, true)
    );
    let asked = desk.human.confirmed.lock().unwrap().pop().unwrap();
    assert_eq!(
        (asked.session_id.as_str(), asked.computer.as_str(), asked.pc_name.as_str()),
        ("s1", "OMA-PC", "Müller office")
    );
    assert_eq!((asked.note.as_str(), asked.replaces.as_str()), ("every night", ""));
    let sent: proto::PairRequest = pc.expect(typ::PAIR_REQUEST).await.parse().unwrap();
    let key = keys::load_or_create(&desk.files).unwrap().verifying_key();
    assert_eq!(
        (sent.pc_name.as_str(), sent.supporter_key.as_slice(), sent.note.as_str()),
        ("Müller office", &key.to_bytes()[..], "every night")
    );
    assert_eq!(listed(&desk), [("Müller office".into(), id(1))]);
    assert_eq!(api.list_devices().await.unwrap()[0].id, id(1));
    let got = until(&mut feed, "ok").await;
    assert_eq!(
        got[1..].iter().map(|e| (e.op, e.detail.as_str(), e.outcome.as_str())).collect::<Vec<_>>(),
        [
            ("pair", "Müller office", "waiting for approval"),
            ("pair", "Müller office", "running"),
            ("pair", "Müller office", "ok"),
        ]
    );
    let line = desk.log.lines("pair").pop().unwrap();
    assert_eq!(
        (&line["pc_name"], &line["approval"], line.get("error")),
        (&json!("Müller office"), &json!("given"), None)
    );

    // Not confirmed: the helpee is not asked.
    *desk.human.yes.lock().unwrap() = false;
    assert!(matches!(m.request_permanent(&go_on(), "s1", "Home", "").await, Err(Error::NotConfirmed)));
    assert!(matches!(m.request_permanent(&go_on(), "s1", "\u{202e} ", "").await, Err(Error::Other(_))));
    assert!(pc.quiet());
    assert_eq!(desk.log.lines("pair")[1]["approval"], "declined");
    assert!(matches!(m.request_permanent(&go_on(), "s9", "Home", "").await, Err(Error::UnknownSession(_))));
}

#[tokio::test]
async fn no_relay_needed() {
    let desk = Desk::new(Human::new(Mode::Supervised, true));
    let (m, ..) = desk.session_with(Options::default(), pairs(allowed(1))).await;
    m.request_permanent(&go_on(), "s1", "Office", "").await.unwrap();
    assert_eq!(listed(&desk), [("Office".into(), id(1))]);
}

#[tokio::test]
async fn refused_or_wrong_answers() {
    let desk = Desk::new(Human::new(Mode::Supervised, true));
    let mut bad_id = allowed(1);
    bad_id["device_id"] = "xyz".into();
    let mut bad_key = allowed(1);
    bad_key["device_key"] = "AAAA".into();
    let nothing_saved = "the PC answered with an invalid device ID or key; nothing was saved";
    for (answer, want) in [
        (json!({"allowed": false}), "the helpee did not allow permanent access"),
        (bad_id, nothing_saved),
        (bad_key, nothing_saved),
    ] {
        let (m, ..) = desk.session_with(Options::default(), pairs(answer)).await;
        assert_eq!(m.request_permanent(&go_on(), "s1", "Office", "").await.unwrap_err().to_string(), want);
    }
    let mut answers = helpful();
    let old = move |e: &Envelope| {
        if e.typ == typ::PAIR_REQUEST {
            Some((typ::ERROR, json!({"message": "unknown message type"})))
        } else {
            answers(e)
        }
    };
    let (m, ..) = desk.session(old).await;
    assert!(matches!(m.request_permanent(&go_on(), "s1", "Office", "").await, Err(Error::PermanentNotSupported)));
    assert!(listed(&desk).is_empty());
}

/// A name that is taken is put to the supporter as a replacement; the old ID
/// goes at the relay too, even if the new one could not be registered.
#[tokio::test]
async fn replacing_a_pc() {
    let (relay, desk) = (TestRelay::start(), Desk::new(Human::new(Mode::Supervised, true)));
    let api = Api::new(&relay.url, &relay.token);
    let pair = |url: String, token: String, n| {
        let desk = &desk;
        async move {
            let (m, ..) = desk.session_with(with(&url, &token), pairs(allowed(n))).await;
            m.request_permanent(&go_on(), "s1", "OFFICE", "").await
        }
    };
    let here = || (relay.url.clone(), relay.token.clone());
    let (url, token) = here();
    let (m, ..) = desk.session_with(with(&url, &token), pairs(allowed(1))).await;
    m.request_permanent(&go_on(), "s1", "Office", "").await.unwrap();
    // The same PC again keeps one entry.
    pair(url.clone(), token.clone(), 1).await.unwrap();
    assert_eq!(desk.human.confirmed.lock().unwrap().last().unwrap().replaces, "Office");
    assert_eq!(listed(&desk), [("OFFICE".into(), id(1))]);
    assert!(desk.log.lines("unregister_old").is_empty());

    pair(url.clone(), token.clone(), 2).await.unwrap();
    assert_eq!(listed(&desk), [("OFFICE".into(), id(2))]);
    assert_eq!(api.list_devices().await.unwrap().iter().map(|d| d.id.clone()).collect::<Vec<_>>(), [id(2)]);
    let line = desk.log.lines("unregister_old").pop().unwrap();
    assert_eq!((&line["device"], &line["outcome"]), (&json!(id(1)), &json!("removed")));

    // Someone else's ID can't be registered: the PC is set up all the same.
    let eve = relay.server.accounts().add("Eve").unwrap();
    let key = SigningKey::from_bytes(&[3; 32]).verifying_key();
    Api::new(&relay.url, &eve).register_device(&id(3), &key, "x").await.unwrap();
    let e = pair(url, token, 3).await.unwrap_err();
    assert!(matches!(e, Error::NotRegistered { stale: None, .. }), "{e}");
    assert_eq!(listed(&desk), [("OFFICE".into(), id(3))]);
    assert!(api.list_devices().await.unwrap().is_empty(), "the old ID is removed");

    // The relay does not answer: both are told.
    relay.stop();
    let (url, token) = here();
    let e = pair(url, token, 4).await.unwrap_err();
    assert!(matches!(&e, Error::NotRegistered { stale: Some(s), .. } if s.id == id(3)), "{e}");
    assert!(
        e.to_string().contains("run request_permanent_access again): ")
            && e.to_string().contains(&format!("supporter devices remove {}", id(3))),
        "{e}"
    );
    assert!(desk.log.lines("unregister_old").pop().unwrap()["error"].is_string());
}

/// The confirmation closes when the session ends or the call is given up.
#[tokio::test]
async fn confirmation_closes() {
    let desk = Desk::new(Human::new(Mode::Supervised, true).away());
    let (m, _s, mut pc) = desk.session_with(Options::default(), pairs(allowed(1))).await;
    let mut feed = m.feed().subscribe();
    let ask = |c: nh_core::CancellationToken| {
        let m = m.clone();
        tokio::spawn(async move { m.request_permanent(&c, "s1", "Office", "").await })
    };
    let cancel = go_on();
    let r = ask(cancel.clone());
    until(&mut feed, "waiting for approval").await;
    cancel.cancel();
    assert!(matches!(soon(r).await.unwrap(), Err(Error::NotConfirmed)));
    let r = ask(go_on());
    until(&mut feed, "waiting for approval").await;
    pc.send(typ::END, "", json!({"reason": "helper closed"})).await;
    assert!(matches!(soon(r).await.unwrap(), Err(Error::SessionEnded { .. })));
    pc.expect(typ::START).await;
    assert!(pc.quiet() && listed(&desk).is_empty());
}
