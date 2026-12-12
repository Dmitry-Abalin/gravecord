//! The whole chain without a window: gateway answers, two `dc-voice` clients in a call on the simulated voice server
//! (signalling, UDP, transport encryption, DAVE), a Go Live stream sent by one and watched by the other, decoded
//! pictures counted where the viewer receives them. Scenario (a) of the simulator's report, then (b) with the server's
//! feedback switched. Small pictures, generous bounds: it must hold on a loaded machine.
use dc_callsim::{Feedback, Setup, Sim};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn wait(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    eprintln!("waiting: {what}");
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < limit, "{what} within {limit:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_stream_flows_end_to_end_and_survives_feedback_changes() {
    let dispatches: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
    let seen = dispatches.clone();
    let sim = Sim::start(
        Setup {
            me: 1000,
            my_session: "test-session".into(),
            guild: 0,
            channel: 3000,
            people: vec![2001, 2002],
        },
        Arc::new(move |name, data| seen.lock().unwrap().push((name, data))),
    )
    .unwrap();
    sim.peer_add("a", false);
    sim.peer_add("b", false);
    wait("both participants connect", Duration::from_secs(15), || {
        sim.peer_connected("a") && sim.peer_connected("b")
    });

    // (a) b goes live, a watches.
    sim.peer_stream_start("b", 320, 180, 30, dc_media::sim::Content::Motion);
    std::thread::sleep(Duration::from_millis(300));
    sim.peer_watch("a", "b");
    wait(
        "a's first picture of b's stream",
        Duration::from_secs(10),
        || {
            sim.peer_summary("a", "b", "stream", Duration::from_secs(60))
                .is_some_and(|summary| summary.pictures > 0)
        },
    );
    std::thread::sleep(Duration::from_secs(2));
    let watched = sim
        .peer_summary("a", "b", "stream", Duration::from_secs(2))
        .unwrap();
    assert!(
        watched.fps > 8.0,
        "{}\n{}",
        watched.line(),
        sim.stats(Duration::from_secs(5))
    );
    assert!(watched.longest_gap_ms < 1500, "{}", watched.line());
    assert_eq!(watched.size, (320, 180));
    // The app heard of the stream through b's voice state.
    assert!(dispatches.lock().unwrap().iter().any(|(name, data)| {
        name == "VOICE_STATE_UPDATE" && data["user_id"] == "2002" && data["self_stream"] == true
    }));

    // (b) a goes live, b watches; then the server stops all feedback and the stream keeps flowing.
    sim.peer_stream_start("a", 320, 180, 30, dc_media::sim::Content::Static);
    std::thread::sleep(Duration::from_millis(300));
    sim.peer_watch("b", "a");
    wait(
        "b's first picture of a's stream",
        Duration::from_secs(10),
        || {
            sim.peer_summary("b", "a", "stream", Duration::from_secs(60))
                .is_some_and(|summary| summary.pictures > 0)
        },
    );
    sim.set_feedback(Feedback {
        transport_cc: false,
        receiver_reports: false,
        remb: false,
    });
    std::thread::sleep(Duration::from_secs(2));
    let silent = sim
        .peer_summary("b", "a", "stream", Duration::from_secs(2))
        .unwrap();
    // A static desktop may skip identical pictures, so only delivery is asserted.
    assert!(silent.pictures > 0, "{}", silent.line());
    let report = sim.conn_report("a", true).expect("a's stream connection");
    assert!(
        report.series.video_in.iter().sum::<u64>() > 10_000,
        "{report:?}"
    );

    // Everything goes when they leave.
    sim.peer_leave("a");
    sim.peer_leave("b");
    wait("every connection closes", Duration::from_secs(10), || {
        sim.connections() == 0
    });
    assert_eq!(dc_voice::sim::refused_endpoints(), 0);
}

#[test]
fn peer_leave_in_two_person_call_keeps_voice_and_go_live_stream_connected() {
    let dispatches: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
    let seen = dispatches.clone();
    let sim = Sim::start(
        Setup {
            me: 1000,
            my_session: "test-session".into(),
            guild: 0,
            channel: 3001,
            people: vec![2001, 2002],
        },
        Arc::new(move |name, data| seen.lock().unwrap().push((name, data))),
    )
    .unwrap();
    sim.peer_add("a", false);
    sim.peer_add("b", false);
    wait("both participants connect", Duration::from_secs(15), || {
        sim.peer_connected("a") && sim.peer_connected("b")
    });

    // Wait for initial DAVE group readiness before a starts Go Live and b watches.
    sim.peer_stream_start("a", 320, 180, 30, dc_media::sim::Content::Motion);
    std::thread::sleep(Duration::from_millis(300));
    sim.peer_watch("b", "a");
    wait(
        "b receives a's stream pictures",
        Duration::from_secs(10),
        || {
            sim.peer_summary("b", "a", "stream", Duration::from_secs(60))
                .is_some_and(|summary| summary.pictures > 0)
        },
    );

    // Remote peer leaves cleanly: SFU sends op 13 ClientDisconnect and op 27 Remove (2 -> 1).
    sim.peer_leave("b");
    std::thread::sleep(Duration::from_secs(2));

    // Sole surviving streamer must keep BOTH voice and Go Live stream alive across removal.
    assert!(sim.peer_connected("a"), "voice disconnected when peer left");
    assert!(
        sim.conn_report("a", false).is_some(),
        "voice connection vanished when peer left"
    );
    assert!(
        sim.conn_report("a", true).is_some(),
        "Go Live stream connection vanished when peer left"
    );
    let events = sim.peer_events("a");
    assert!(
        !events.iter().any(|event| event.contains("] Disconnected")),
        "unexpected disconnect for sole survivor: {events:?}"
    );

    sim.peer_leave("a");
    wait("every connection closes", Duration::from_secs(10), || {
        sim.connections() == 0
    });
    assert_eq!(dc_voice::sim::refused_endpoints(), 0);
}

#[test]
fn repairs_continue_after_an_op_12_moves_the_retransmission_ssrc_mid_stream() {
    let sim = Sim::start(
        Setup {
            me: 1000,
            my_session: "test-session".into(),
            guild: 0,
            channel: 3002,
            people: vec![2001, 2002],
        },
        Arc::new(|_, _| {}),
    )
    .unwrap();
    sim.peer_add("a", false);
    sim.peer_add("b", false);
    wait("both participants connect", Duration::from_secs(15), || {
        sim.peer_connected("a") && sim.peer_connected("b")
    });
    let session = sim.peer_session("a").unwrap();
    let owner = sim.peer_user("b").unwrap();
    let received = || dc_voice::sim::stream_received(&session, owner).unwrap_or_default();

    sim.peer_stream_start("b", 320, 180, 30, dc_media::sim::Content::Motion);
    std::thread::sleep(Duration::from_millis(300));
    sim.peer_watch("a", "b");
    wait(
        "a's first picture of b's stream",
        Duration::from_secs(10),
        || {
            sim.peer_summary("a", "b", "stream", Duration::from_secs(60))
                .is_some_and(|summary| summary.pictures > 0)
        },
    );
    // Holes in a's path, which retransmissions fill.
    sim.set_link(
        "a",
        dc_callsim::Shape {
            loss_percent: 5.0,
            ..dc_callsim::Shape::default()
        },
    );
    wait(
        "a repairs holes on the announced RTX SSRC",
        Duration::from_secs(15),
        || received().repaired >= 3,
    );

    let moved = sim.stream_move_rtx("b");
    assert!(moved.contains("moved"), "{moved}");
    // Retransmissions already on their way when the op 12 lands may arrive first; give it a second.
    std::thread::sleep(Duration::from_secs(1));
    let settled = received();
    wait(
        "a repairs holes on the moved RTX SSRC",
        Duration::from_secs(15),
        || received().repaired >= settled.repaired + 3,
    );
    let after = received();
    assert_eq!(
        after.rtx_unknown_ssrc,
        settled.rtx_unknown_ssrc,
        "retransmissions on the moved SSRC are bound: {after:?}\n{}",
        sim.log().join("\n")
    );
    assert!(after.rtx_received > settled.rtx_received, "{after:?}");
    let moved = sim
        .conn_report("b", true)
        .expect("b's stream connection")
        .rtx_moved;
    assert!(
        moved > 0,
        "the server forwarded retransmissions on the moved SSRC"
    );

    sim.peer_leave("a");
    sim.peer_leave("b");
    wait("every connection closes", Duration::from_secs(10), || {
        sim.connections() == 0
    });
}

/// The sharer's stream audio reaches a viewer: the sound goes out on the stream connection's audio SSRC, the op 12
/// that announces the video names that SSRC, and the viewer plays it. Checked for the first viewer and for one that
/// starts watching after the sound has already been flowing.
#[test]
fn a_viewer_hears_the_stream_audio_of_the_sharer() {
    let sim = Sim::start(
        Setup {
            me: 1000,
            my_session: "test-session".into(),
            guild: 0,
            channel: 3003,
            people: vec![2001, 2002, 2003],
        },
        Arc::new(|_, _| {}),
    )
    .unwrap();
    sim.peer_add("a", false);
    sim.peer_add("b", false);
    sim.peer_add("c", false);
    wait(
        "every participant connects",
        Duration::from_secs(15),
        || sim.peer_connected("a") && sim.peer_connected("b") && sim.peer_connected("c"),
    );
    let tone = dc_voice::sim::plan(&sim.peer_session("b").unwrap())
        .share_tone_hz
        .expect("b's share carries a tone");
    let heard = |name: &str| {
        let session = sim.peer_session(name).unwrap();
        dc_voice::sim::report(&session)
            .tones
            .iter()
            .find(|(hz, _)| *hz == tone)
            .map_or(0.0, |(_, level)| *level)
    };

    sim.peer_stream_start("b", 320, 180, 30, dc_media::sim::Content::Motion);
    std::thread::sleep(Duration::from_millis(300));
    sim.peer_watch("a", "b");
    wait(
        "a's first picture of b's stream",
        Duration::from_secs(10),
        || {
            sim.peer_summary("a", "b", "stream", Duration::from_secs(60))
                .is_some_and(|summary| summary.pictures > 0)
        },
    );
    wait("a hears b's stream audio", Duration::from_secs(10), || {
        heard("a") > 0.02
    });

    // c starts watching once b's sound has long been going out.
    std::thread::sleep(Duration::from_secs(2));
    sim.peer_watch("c", "b");
    wait(
        "c's first picture of b's stream",
        Duration::from_secs(10),
        || {
            sim.peer_summary("c", "b", "stream", Duration::from_secs(60))
                .is_some_and(|summary| summary.pictures > 0)
        },
    );
    wait("c hears b's stream audio", Duration::from_secs(10), || {
        heard("c") > 0.02
    });

    sim.peer_leave("a");
    sim.peer_leave("b");
    sim.peer_leave("c");
    wait("every connection closes", Duration::from_secs(10), || {
        sim.connections() == 0
    });
}
