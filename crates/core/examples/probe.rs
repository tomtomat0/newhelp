//! Talks to another build of NewHelp through a relay, to check that both
//! speak the same protocol: `probe helper|supporter|device|supdevice RELAY TOKEN|- ARG`.
use ed25519_dalek::SigningKey;
use nh_core::{code, relay_client as rc, secure};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let (dev, sup) = (SigningKey::from_bytes(&[1; 32]), SigningKey::from_bytes(&[2; 32]));
    let id = "07070707070707070707070707070707";
    let ch = match a[0].as_str() {
        "helper" => {
            let h = rc::dial_helper(&a[1]).await?;
            println!("{} 1355", h.channel);
            println!("paired {}", h.wait_paired().await?);
            secure::handshake(h.conn(), secure::Role::Helper, "1355").await?
        }
        "supporter" => {
            let (c, s) = code::parse_code(&a[3])?;
            secure::handshake(rc::dial_supporter(&a[1], &a[2], &c).await?, secure::Role::Supporter, &s).await?
        }
        "device" => {
            let d = rc::DeviceConn::dial(&a[1], id, &dev).await?;
            println!("ready");
            let (c, name) = rc::dial_device_session(&a[1], &d.next().await?).await?;
            println!("paired {name}");
            secure::pinned_handshake(c, secure::Role::Helper, [7; 16], &dev, &sup.verifying_key()).await?
        }
        _ => {
            let api = rc::Api::new(&a[1], &a[2]);
            api.register_device(id, &dev.verifying_key(), "Büro").await?;
            println!("{:?}", api.list_devices().await?);
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            secure::pinned_handshake(
                rc::dial_supporter_device(&a[1], &a[2], id).await?,
                secure::Role::Supporter,
                [7; 16],
                &sup,
                &dev.verifying_key(),
            )
            .await?
        }
    };
    ch.send(&vec![b'r'; 3_000_000]).await?;
    let m = ch.recv().await?;
    println!("got {} {:?}", m.len(), m[0] as char);
    ch.close().await;
    Ok(())
}
