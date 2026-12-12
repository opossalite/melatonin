//! End-to-end MPRIS test over a real D-Bus session, acting as an MPRIS client.
//!
//! It registers a player on the bus, so it only runs when `MELATONIN_TEST_DBUS=1` is set, and
//! it must be pointed at a PRIVATE bus, never your login session:
//!
//!   distrobox-enter -n diamond -- env MELATONIN_TEST_DBUS=1 dbus-run-session -- \
//!       cargo test -p melatonin-mpris --test dbus
//!
//! Otherwise the test returns immediately.
#![allow(clippy::disallowed_methods)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use futures_util::future::{Either, join, select};
use melatonin_audio::PlayState;
use melatonin_core::model::{PlaybackSource, RepeatMode, TrackMeta};
use melatonin_core::queue::QueueEntry;
use melatonin_mpris::{Hooks, start_with_name};
use melatonin_service::{ArtworkTarget, Event, PlayerCommand, PlayerSnapshot};
use mpris_server::zbus::proxy::{Builder as ProxyBuilder, CacheProperties};
use mpris_server::zbus::{Connection, Proxy};
use mpris_server::zbus::{ObjectPath, OwnedVariant};

fn snapshot(state: PlayState, with_track: bool) -> PlayerSnapshot {
    PlayerSnapshot {
        state,
        current: with_track.then(|| QueueEntry {
            id: 42,
            path: "/music/song.flac".into(),
            source: PlaybackSource::Loose,
        }),
        current_index: with_track.then_some(0),
        duration_ms: with_track.then_some(200_000),
        volume: 0.8,
        volume_locked: false,
        repeat: RepeatMode::Queue,
        shuffle: true,
        output_device: "default".into(),
        stop_after_current: false,
    }
}

async fn wait_until<F: Future<Output = bool>>(what: &str, mut f: impl FnMut() -> F) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !f().await {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        async_io::Timer::after(Duration::from_millis(20)).await;
    }
}

#[test]
fn mpris_round_trip() {
    if std::env::var("MELATONIN_TEST_DBUS").is_err() {
        eprintln!("skipped: set MELATONIN_TEST_DBUS=1 and run under dbus-run-session");
        return;
    }
    let bus_name = format!("org.mpris.MediaPlayer2.melatonin_test{}", std::process::id());
    let suffix = bus_name.trim_start_matches("org.mpris.MediaPlayer2.").to_string();

    let commands: Rc<RefCell<Vec<PlayerCommand>>> = Rc::default();
    let raised = Rc::new(Cell::new(false));
    let position = Rc::new(Cell::new(Some(10_000u64)));

    async_io::block_on(async {
        let hooks = Hooks {
            send: {
                let c = commands.clone();
                Rc::new(move |cmd| c.borrow_mut().push(cmd))
            },
            position_ms: {
                let p = position.clone();
                Rc::new(move || p.get())
            },
            lookup: Box::new(|_| {
                Some(TrackMeta {
                    title: Some("Test Song".into()),
                    artists: vec!["Test Artist".into()],
                    album: Some("Test Album".into()),
                    track_number: Some(3),
                    ..Default::default()
                })
            }),
            raise: {
                let r = raised.clone();
                Rc::new(move || r.set(true))
            },
            quit: Rc::new(|| {}),
        };
        let started = start_with_name(hooks, &suffix).await.expect("register on the bus");
        let mpris = started.mpris.clone();

        let scenario = async {
            let conn = Connection::session().await.unwrap();
            // No property cache: `Position` never emits PropertiesChanged, and real clients
            // (playerctl, the shell) read it with a fresh `Get` each time.
            let player: Proxy<'_> = ProxyBuilder::new(&conn)
                .destination(bus_name.as_str())
                .path("/org/mpris/MediaPlayer2")
                .interface("org.mpris.MediaPlayer2.Player")
                .cache_properties(CacheProperties::No)
                .build()
                .await
                .unwrap();
            let root = Proxy::new(
                &conn,
                bus_name.as_str(),
                "/org/mpris/MediaPlayer2",
                "org.mpris.MediaPlayer2",
            )
            .await
            .unwrap();

            // Idle: nothing to control.
            assert_eq!(
                player.get_property::<String>("PlaybackStatus").await.unwrap(),
                "Stopped"
            );
            assert!(!player.get_property::<bool>("CanPlay").await.unwrap());
            assert_eq!(root.get_property::<String>("Identity").await.unwrap(), "Melatonin");
            assert_eq!(
                root.get_property::<String>("DesktopEntry").await.unwrap(),
                "io.github.opossalite.Melatonin"
            );

            // Media keys → commands.
            player.call_method("PlayPause", &()).await.unwrap();
            player.call_method("Next", &()).await.unwrap();
            player.call_method("Previous", &()).await.unwrap();
            player.call_method("Stop", &()).await.unwrap();
            root.call_method("Raise", &()).await.unwrap();
            assert!(raised.get());
            assert_eq!(
                *commands.borrow(),
                [
                    PlayerCommand::TogglePlayPause,
                    PlayerCommand::Next,
                    PlayerCommand::Previous,
                    PlayerCommand::Stop
                ]
            );
            commands.borrow_mut().clear();

            // A track starts playing: properties follow.
            mpris.on_event(&Event::Player(Box::new(snapshot(PlayState::Playing, true))));
            wait_until("PlaybackStatus=Playing", || async {
                player.get_property::<String>("PlaybackStatus").await.unwrap() == "Playing"
            })
            .await;
            assert_eq!(player.get_property::<String>("LoopStatus").await.unwrap(), "Playlist");
            assert!(player.get_property::<bool>("Shuffle").await.unwrap());
            assert!(player.get_property::<bool>("CanSeek").await.unwrap());
            assert!((player.get_property::<f64>("Volume").await.unwrap() - 0.8).abs() < 1e-9);
            let md: HashMap<String, OwnedVariant> = player.get_property("Metadata").await.unwrap();
            assert_eq!(
                String::try_from(md["xesam:title"].try_clone().unwrap()).unwrap(),
                "Test Song"
            );
            assert_eq!(
                Vec::<String>::try_from(md["xesam:artist"].try_clone().unwrap()).unwrap(),
                ["Test Artist"]
            );
            assert_eq!(
                i64::try_from(md["mpris:length"].try_clone().unwrap()).unwrap(),
                200_000_000
            );
            let trackid = ObjectPath::try_from(md["mpris:trackid"].try_clone().unwrap()).unwrap();
            assert_eq!(trackid.as_str(), "/io/github/opossalite/Melatonin/track/42");

            // The cover arrives later, as a thumbnail event; a cover for another file is ignored.
            mpris.on_event(&Event::Artwork {
                target: ArtworkTarget::Track("/music/other.flac".into()),
                size: 384,
                path: Some("/cache/other.png".into()),
            });
            mpris.on_event(&Event::Artwork {
                target: ArtworkTarget::Track("/music/song.flac".into()),
                size: 384,
                path: Some("/cache/my art.png".into()),
            });
            wait_until("artUrl", || async {
                let md: HashMap<String, OwnedVariant> = player.get_property("Metadata").await.unwrap();
                md.get("mpris:artUrl")
                    .is_some_and(|v| String::try_from(v.try_clone().unwrap()).unwrap() == "file:///cache/my%20art.png")
            })
            .await;

            // Position is whatever the app pushed last.
            mpris.set_position(12_345);
            wait_until("Position", || async {
                player.get_property::<i64>("Position").await.unwrap() == 12_345_000
            })
            .await;

            // Relative seek uses the live clock (10 s) + offset; absolute seek checks the track id.
            player.call_method("Seek", &(5_000_000i64,)).await.unwrap();
            player
                .call_method("SetPosition", &(&trackid, 60_000_000i64))
                .await
                .unwrap();
            let other = ObjectPath::try_from("/io/github/opossalite/Melatonin/track/7").unwrap();
            player
                .call_method("SetPosition", &(&other, 60_000_000i64))
                .await
                .unwrap(); // ignored
            player.call_method("Seek", &(1_000_000_000i64,)).await.unwrap(); // past the end → Next
            assert_eq!(
                *commands.borrow(),
                [
                    PlayerCommand::Seek(15_000),
                    PlayerCommand::Seek(60_000),
                    PlayerCommand::Next
                ]
            );
            commands.borrow_mut().clear();

            // Properties set by clients become commands.
            player.set_property("Volume", 0.5f64).await.unwrap();
            player.set_property("Shuffle", false).await.unwrap();
            player.set_property("LoopStatus", "Track").await.unwrap();
            assert_eq!(
                *commands.borrow(),
                [
                    PlayerCommand::SetVolume(0.5),
                    PlayerCommand::SetShuffle(false),
                    PlayerCommand::SetRepeat(RepeatMode::Track)
                ]
            );

            // Playback ends: back to idle with "no track".
            mpris.on_event(&Event::Player(Box::new(snapshot(PlayState::Stopped, false))));
            wait_until("Stopped", || async {
                player.get_property::<String>("PlaybackStatus").await.unwrap() == "Stopped"
                    && !player.get_property::<bool>("CanPlay").await.unwrap()
            })
            .await;
            let md: HashMap<String, OwnedVariant> = player.get_property("Metadata").await.unwrap();
            assert!(!md.contains_key("xesam:title"));
        };

        // The server and update tasks run until the scenario is done.
        futures_util::pin_mut!(scenario);
        let background = join(started.server, started.updates);
        futures_util::pin_mut!(background);
        match select(scenario, background).await {
            Either::Left(_) => {}
            Either::Right(_) => panic!("MPRIS tasks ended before the scenario finished"),
        }
    });
}
