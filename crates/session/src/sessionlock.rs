use crate::session::{LockError, LockFn};
use nh_platform::device;
use std::sync::Arc;

/// The one-time helper's [`crate::Deps::lock`]: one session per PC, so it
/// takes the PC's session lock if it is free, once, without waiting. If
/// another session (a permanent one, most likely) holds it, the session is
/// refused as busy, naming the supporter the PC is paired with (from `load`,
/// the device store's; nobody if there is none). If the lock can't be
/// checked, the session is refused too.
pub fn session_lock(
    lock: Arc<dyn device::Lock>,
    load: impl Fn() -> device::Result<device::State> + Send + Sync + 'static,
) -> LockFn {
    Arc::new(move || {
        lock.try_lock()?.ok_or_else(|| {
            let pairing = load().ok().and_then(|st| st.pairing);
            LockError::Busy { supporter: pairing.map(|p| p.supporter_name).unwrap_or_default() }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use device::{Error, Release};

    struct Fake(fn() -> device::Result<Option<Release>>);

    impl device::Lock for Fake {
        fn try_lock(&self) -> device::Result<Option<Release>> {
            self.0()
        }
    }

    #[test]
    fn free_busy_and_failed() {
        let paired = || {
            let (device_id, key) = device::new_identity();
            let supporter_key = key.verifying_key();
            let pairing = Some(device::Pairing {
                supporter_name: "Anna".into(),
                supporter_key,
                screen_away: false,
                paired: None,
            });
            Ok(device::State {
                device_id,
                key,
                relay_url: String::new(),
                lang: "de".into(),
                pairing,
                last_client_end: None,
                registration: device::Registration::Known,
                no_lan: false,
            })
        };
        assert!(session_lock(Arc::new(Fake(|| Ok(Some(Release::new(|| ()))))), paired)().is_ok());
        let busy = session_lock(Arc::new(Fake(|| Ok(None))), paired)();
        assert!(matches!(busy, Err(LockError::Busy { supporter }) if supporter == "Anna"));
        let busy = session_lock(Arc::new(Fake(|| Ok(None))), || Err(Error::NoState))();
        assert!(matches!(busy, Err(LockError::Busy { supporter }) if supporter.is_empty()));
        assert!(matches!(
            session_lock(Arc::new(Fake(|| Err(Error::Unsafe("x".into())))), paired)(),
            Err(LockError::Unsafe(_))
        ));
        assert!(matches!(
            session_lock(Arc::new(Fake(|| Err(Error::WindowsOnly))), paired)(),
            Err(LockError::Failed(_))
        ));
    }
}
