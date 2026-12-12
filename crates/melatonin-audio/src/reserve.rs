//! Exclusive use of a sound card (spec §12, plan 5.5) through the freedesktop
//! `org.freedesktop.ReserveDevice1` protocol, which PipeWire, PulseAudio and JACK follow.
//!
//! Whoever owns the bus name `org.freedesktop.ReserveDevice1.Audio<card>` has the card. To take
//! it we ask the owner to release it (`RequestRelease(our priority)`); a sound server gives it
//! up when our priority is higher than its own, then we replace it as owner. While Melatonin
//! holds the name it refuses to give the card away, and dropping [`Reservation`] hands it back
//! (the sound server then takes the card again).
//!
//! Without a session bus there is nobody to coordinate with: that is not an error.

use std::time::Duration;

use zbus::fdo::{DBusProxy, RequestNameFlags, RequestNameReply};
use zbus::{Connection, block_on, interface};

/// Above the priorities sound servers use for themselves (PulseAudio and PipeWire use 0 and
/// below), like JACK.
pub const PRIORITY: i32 = 10;
const INTERFACE: &str = "org.freedesktop.ReserveDevice1";

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum ReserveError {
    #[error("the device is in use by another application")]
    InUse,
    #[error("no session bus: {0}")]
    NoBus(String),
    #[error("D-Bus: {0}")]
    Bus(String),
}

fn bus(e: zbus::Error) -> ReserveError {
    ReserveError::Bus(e.to_string())
}

pub fn bus_name(card: &str) -> String {
    format!("org.freedesktop.ReserveDevice1.Audio{card}")
}

fn object_path(card: &str) -> String {
    format!("/org/freedesktop/ReserveDevice1/Audio{card}")
}

/// The ALSA card in a device id like `alsa:hw:2` (only plain card numbers can be reserved).
pub fn card_of(device_id: &str) -> Option<String> {
    let card = device_id.strip_prefix("alsa:hw:")?;
    let card = card.split(',').next()?;
    card.chars()
        .all(|c| c.is_ascii_digit())
        .then(|| card.to_string())
        .filter(|c| !c.is_empty())
}

struct Holder {
    priority: i32,
    app: String,
    device: String,
    /// Melatonin never gives the card away while it plays; test holders may.
    gives_way: bool,
}

#[interface(name = "org.freedesktop.ReserveDevice1")]
impl Holder {
    fn request_release(&self, priority: i32) -> bool {
        self.gives_way && priority > self.priority
    }
    #[zbus(property)]
    fn priority(&self) -> i32 {
        self.priority
    }
    #[zbus(property)]
    fn application_name(&self) -> String {
        self.app.clone()
    }
    #[zbus(property)]
    fn application_device_name(&self) -> String {
        self.device.clone()
    }
}

/// The card is ours while this lives.
pub struct Reservation {
    conn: Connection,
    name: String,
}

impl std::fmt::Debug for Reservation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reservation").field("name", &self.name).finish()
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let _ = block_on(self.conn.release_name(self.name.as_str()));
    }
}

/// Whether a name request made us the owner. zbus reports "someone else has it" as an error.
fn owned(reply: zbus::Result<RequestNameReply>) -> Result<bool, ReserveError> {
    match reply {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => Ok(true),
        Ok(RequestNameReply::Exists | RequestNameReply::InQueue) | Err(zbus::Error::NameTaken) => Ok(false),
        Err(e) => Err(bus(e)),
    }
}

/// Take card `card` for Melatonin. Blocks for at most a few hundred ms; call it off the UI thread.
pub fn reserve(card: &str, device_name: &str) -> Result<Reservation, ReserveError> {
    reserve_with(card, device_name, PRIORITY, false)
}

fn reserve_with(card: &str, device_name: &str, priority: i32, gives_way: bool) -> Result<Reservation, ReserveError> {
    block_on(async {
        let holder = Holder {
            priority,
            app: "Melatonin".into(),
            device: device_name.into(),
            gives_way,
        };
        let conn = zbus::connection::Builder::session()
            .serve_at(object_path(card), holder)
            .build()
            .await
            .map_err(|e| ReserveError::NoBus(e.to_string()))?;
        let name = bus_name(card);
        let mut flags = RequestNameFlags::DO_NOT_QUEUE;
        if gives_way {
            flags |= RequestNameFlags::ALLOW_REPLACEMENT;
        }
        if owned(conn.request_name_with_flags(name.as_str(), flags).await)? {
            return Ok(Reservation { conn, name });
        }
        // Someone has it: ask them to let go.
        let wanted: zbus::names::BusName<'_> = name.as_str().try_into().map_err(bus)?;
        let owner = DBusProxy::new(&conn)
            .await
            .map_err(bus)?
            .get_name_owner(wanted)
            .await
            .map_err(|e| ReserveError::Bus(e.to_string()))?;
        let reply = conn
            .call_method(
                Some(owner.as_str()),
                object_path(card),
                Some(INTERFACE),
                "RequestRelease",
                &(priority,),
            )
            .await
            .map_err(bus)?;
        let released: bool = reply.body().deserialize().map_err(bus)?;
        if !released {
            return Err(ReserveError::InUse);
        }
        // The owner may drop the name itself or let us replace it; give it a moment either way.
        for _ in 0..10 {
            let reply = conn
                .request_name_with_flags(name.as_str(), flags | RequestNameFlags::REPLACE_EXISTING)
                .await;
            if owned(reply)? {
                return Ok(Reservation { conn, name });
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        Err(ReserveError::InUse)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_numbers_come_from_hw_ids() {
        assert_eq!(card_of("alsa:hw:2").as_deref(), Some("2"));
        assert_eq!(card_of("alsa:hw:1,0").as_deref(), Some("1"));
        assert_eq!(card_of("alsa:hw:PCH"), None);
        assert_eq!(card_of("pipewire:foo"), None);
        assert_eq!(card_of("alsa:hw:"), None);
    }

    /// Needs a private session bus: run under `dbus-run-session` with MELATONIN_TEST_DBUS=1
    /// (never on the desktop's bus, where a real sound server owns the real cards).
    #[test]
    fn a_sound_server_gives_way_and_a_player_keeps_it() {
        if std::env::var_os("MELATONIN_TEST_DBUS").is_none() {
            eprintln!("skipped: set MELATONIN_TEST_DBUS=1 and run under dbus-run-session");
            return;
        }
        // A pretend sound server holding card 97, willing to give it to higher priorities.
        let server = reserve_with("97", "pretend server", 0, true).unwrap();
        let ours = reserve("97", "DAC").expect("the server gives way");
        drop(server);
        // Another player cannot take it from us.
        assert_eq!(
            reserve_with("97", "other", 100, false).unwrap_err(),
            ReserveError::InUse
        );
        drop(ours);
        // Released: free for the next one.
        let again = reserve("97", "DAC").unwrap();
        drop(again);
        // A holder that never gives way keeps it even from us.
        let stubborn = reserve_with("98", "busy", -100, false).unwrap();
        assert_eq!(reserve("98", "DAC").unwrap_err(), ReserveError::InUse);
        drop(stubborn);
    }
}
