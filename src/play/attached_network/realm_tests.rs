//! Native realm admission against a scripted peer. No game files or realm account required.
use super::*;
use d2_gs::d2gs_messages::{ServerMessage, s2c};
use d2_gs::d2r;
use std::cell::Cell;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::thread;
use std::time::Instant;

mod shared_loopback;

const PROFILE: Profile = Profile::new(95032, d2r::ALL_CAPABILITIES);
const TIMEOUT: Duration = Duration::from_secs(5);

#[test]
fn realm_admission_never_claims_an_open_game_or_accepts_a_returned_save() {
    let mode = AdmissionMode::NativeRealm;
    let open = mode.local_game(|| panic!("looked up a local save for a realm ticket"));
    let mut report = WorkerReport {
        attempts: 0,
        startup_sent: false,
        cleanup: Cleanup::Complete,
    };
    let (route, admission) = begin_logon(mode, 7, open.as_ref(), &mut report).unwrap();
    assert_eq!(route, LogonRoute::NativeRealm);
    assert!(admission.is_none());
    assert_eq!(report.attempts, 1);
    assert!(logon_route(mode, 1, Some(b"save")).is_err());
    assert!(logon_route(mode, 8, None).is_err());
    // Without RotW, Warlock (class 7) is refused while Classic/Expansion classes remain playable.
    crate::ruleset::override_rotw_for_thread(Some(false));
    assert_eq!(logon_route(mode, 1, None).unwrap(), LogonRoute::NativeRealm);
    assert_eq!(logon_route(mode, 7, None).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    crate::ruleset::override_rotw_for_thread(None);
    assert_eq!(logon_route(mode, 7, None).unwrap(), LogonRoute::NativeRealm);
    crate::play::observe_save_frame(true, &[0xb0]).unwrap();
    assert_eq!(
        crate::play::observe_save_frame(true, &[0xb3])
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
}

// Exercise the client on either side of the handshake without a socket,
// installed assets, a process-wide ruleset or a local character destination.
mod shared_admission {
    use super::*;
    use crate::play::shared_session;
    use d2_gs::stash::{PORTAL, Snapshot, rewards_frame};

    const SHARED: Profile = Profile::new(95032, d2r::STASH_CAPABILITIES);

    fn report() -> WorkerReport {
        WorkerReport { attempts: 0, startup_sent: false, cleanup: Cleanup::Complete }
    }

    struct Leave(bool);

    impl crate::open_game::LeaveSession for Leave {
        fn send_leave(&mut self) -> io::Result<()> {
            assert!(!self.0, "duplicate Leave");
            self.0 = true;
            Ok(())
        }

        fn set_drain_timeout(&self) -> io::Result<()> {
            panic!("realm attempted a local save drain")
        }

        fn read_return(&mut self, _: &mut Vec<u8>, _: bool) -> io::Result<bool> {
            panic!("realm attempted to read a local save")
        }
    }

    #[test]
    fn shared_ticket_publishes_only_complete_realm_snapshots_and_resets_on_return() {
        let visible = Cell::new(d2r::ALL_CAPABILITIES);
        for visit in 0..2 {
            {
                let caps = SessionCaps::new(|mask| visible.set(mask));
                assert_eq!(visible.get(), 0);
                let mode = AdmissionMode::NativeRealm;
                let local = mode.local_game(|| panic!("realm consulted the TCP/IP handoff"));
                let mut report = report();
                let (route, admission, upload) =
                    prepare_logon(mode, 7, local.as_ref(), &mut report, Some(SHARED)).unwrap();
                assert_eq!(route, LogonRoute::NativeRealm);
                assert!(admission.is_none() && upload.is_none());
                assert_eq!(report.attempts, 1);
                assert!(matches!(report.cleanup, Cleanup::Unverified(NetworkUnverified::Logon)));
                caps.publish(negotiated_caps(SHARED, Some(SHARED)).unwrap());
                assert_eq!(visible.get(), d2r::STASH_CAPABILITIES);
                assert!(crate::play::shared_enabled(Some(SHARED)));

                let _guard = shared_session::install(local.as_ref().map(|game| game.sink.clone()));
                assert!(shared_session::current().is_none());
                crate::chronicle::set_local_player(Some(31));
                assert!(!crate::chronicle::portal_enabled());
                for generation in 1..=2 {
                    let snapshot = Snapshot {
                        generation,
                        final_save: generation == 2,
                        character: Vec::new(),
                        stash: d2_save::stash::Stash::empty_bytes(),
                    };
                    let prior = shared_session::current();
                    let frames = snapshot.frames().unwrap();
                    assert!(frames.len() > 1);
                    for (i, frame) in frames.iter().enumerate() {
                        crate::play::observe_save_frame(true, frame).unwrap();
                        shared_session::receive(frame, 0).unwrap();
                        if i + 1 < frames.len() {
                            assert_eq!(shared_session::current(), prior);
                        }
                    }
                    let (published, bytes, pending) = shared_session::current().unwrap();
                    assert_eq!((published, pending), (generation, false));
                    assert_eq!(bytes.as_ref(), snapshot.stash.as_slice());
                    if generation == 1 && visit == 0 {
                        shared_session::receive(&rewards_frame(1, 31, PORTAL).unwrap(), 0).unwrap();
                        assert!(crate::chronicle::portal_enabled());
                    }
                }
                let mut leave = Leave(false);
                let result = crate::open_game::leave_before_play(&mut leave, local.as_ref().map(|g| g.sink.as_ref()));
                assert!(matches!(
                    before_play_outcome(None, result, &mut report.cleanup),
                    AttachedNetworkOutcome::CancelledAfterLogon
                ));
                assert!(leave.0 && matches!(report.cleanup, Cleanup::Complete));
            }
            assert_eq!(visible.get(), 0);
            assert!(shared_session::current().is_none());
            assert!(crate::chronicle::owners().is_empty());
        }
    }

    #[test]
    fn realm_opt_in_rejects_downgrade_and_unsolicited_upgrade() {
        assert!(!crate::play::shared_enabled(Some(PROFILE)));
        for (offered, accepted) in [
            (Some(SHARED), Some(PROFILE)),
            (Some(SHARED), None),
            (Some(SHARED), Some(Profile { save_version: 96, ..SHARED })),
            (Some(SHARED), Some(Profile { layout: 1, ..SHARED })),
            (Some(SHARED), Some(Profile::new(93847, d2r::STASH_CAPABILITIES))),
            (None, Some(SHARED)),
        ] {
            let visible = Cell::new(d2r::STASH_CAPABILITIES);
            let caps = SessionCaps::new(|mask| visible.set(mask));
            let mut report = report();
            let ready = prepare_logon(AdmissionMode::NativeRealm, 7, None, &mut report, offered).unwrap();
            assert!(matches!(ready, (LogonRoute::NativeRealm, None, None)));
            let result = negotiated_caps(offered.unwrap_or(PROFILE), accepted).map(|mask| caps.publish(mask));
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
            assert_eq!(visible.get(), 0);
            assert_eq!(report.attempts, 1);
            assert!(!report.startup_sent);
            assert!(shared_session::current().is_none());
        }
    }
}

fn connect(peer: impl FnOnce(TcpStream) + Send, published: &Cell<u32>) -> io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let address = listener.local_addr()?;
    listener.set_nonblocking(true)?;
    let caps = SessionCaps::new(|mask| published.set(mask));
    thread::scope(|scope| {
        let server = scope.spawn(move || {
            let deadline = Instant::now() + TIMEOUT;
            let socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e)
                        if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(1))
                    }
                    Err(e) => panic!("realm fixture accept: {e}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket.set_read_timeout(Some(TIMEOUT)).unwrap();
            socket.set_write_timeout(Some(TIMEOUT)).unwrap();
            peer(socket);
        });
        let logon = GameLogon {
            game_hash: 0x1234abcd,
            game_token: 0x7654,
            character_class: 1,
            locale: 0,
            character_name: "Hero",
        };
        let route = logon_route(AdmissionMode::NativeRealm, 1, None)?;
        let result = connect_game(&route, address, &logon, || PROFILE, &caps);
        if result.is_ok() {
            assert_eq!(published.get(), d2r::ALL_CAPABILITIES);
        }
        let result =
            result.and_then(|mut session| crate::open_game::leave_before_play(&mut session, None));
        server.join().unwrap();
        result
    })
}

#[test]
fn profile_precedes_greeting_then_realm_ticket_join_act_and_leave_without_upload() {
    let published = Cell::new(0);
    connect(
        |mut socket| {
            d2r::negotiate_server(&mut socket, PROFILE).unwrap();
            socket.write_all(&[0xaf, 0]).unwrap();
            let mut login = [0; 37];
            socket.read_exact(&mut login).unwrap();
            assert_eq!(&login[..8], &[0x68, 0xcd, 0xab, 0x34, 0x12, 0x54, 0x76, 1]);
            assert_eq!(&login[20..26], b"\0Hero\0");
            let mut ready = ServerMessage::GameFlags(s2c::GameFlags {
                difficulty: 0,
                arena_flags: 0x0800,
                expansion: 1,
                ladder: 0,
            })
            .encode();
            ready.push(0x00);
            socket.write_all(&ready).unwrap();
            let mut command = [0];
            socket.read_exact(&mut command).unwrap();
            assert_eq!(
                command,
                [0x6b],
                "expected JoinAct immediately after the ticket"
            );
            socket.write_all(&[0x02]).unwrap();
            socket.read_exact(&mut command).unwrap();
            assert_eq!(command, [0x69]);
        },
        &published,
    )
    .unwrap();
    assert_eq!(published.get(), 0);
}

#[test]
fn a_realm_disconnect_in_play_retires_the_slot_and_admits_the_next_join() {
    let _lock = crate::play::missile_outcomes_test_lock();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (cut, cut_now) = std::sync::mpsc::channel::<()>();
    let peer = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(TIMEOUT)).unwrap();
        socket.write_all(&[0xaf, 0]).unwrap();
        socket.read_exact(&mut [0; 37]).unwrap();
        let mut ready = ServerMessage::GameFlags(s2c::GameFlags {
            difficulty: 0,
            arena_flags: 0x0800,
            expansion: 1,
            ladder: 0,
        })
        .encode();
        ready.push(0x00);
        socket.write_all(&ready).unwrap();
        socket.read_exact(&mut [0]).unwrap();
        socket.write_all(&[0x02]).unwrap();
        cut_now.recv_timeout(TIMEOUT).unwrap();
        // A packet cut short by the close is a lost connection, not a server end.
        socket.write_all(&[0x15, 0x00]).unwrap();
        socket.shutdown(std::net::Shutdown::Write).unwrap();
        let _ = io::copy(&mut socket, &mut io::sink());
    });
    let ticket = GameTicket {
        address: Ipv4Addr::LOCALHOST,
        port,
        game_hash: 0x1234,
        game_token: 0x5678,
        game_name: "lost-in-play".into(),
        character: Some(("Hero".into(), 1)),
    };

    let mut network = AttachedNetwork::<u32, u32>::default();
    network
        .slot
        .start(1, ticket, || {}, |ticket, control| {
            let mut report = WorkerReport { attempts: 0, startup_sent: false, cleanup: Cleanup::Complete };
            let outcome = run_attached(ticket, None, None, control, false, &mut report);
            (outcome, report)
        })
        .unwrap();
    network.binding = Some((1, 301));

    let deadline = Instant::now() + TIMEOUT * 4;
    let mut presenter = None;
    let (outcome, close) = loop {
        assert!(Instant::now() < deadline, "the session did not end");
        match network.poll_checked(1, 301) {
            None => thread::sleep(Duration::from_millis(2)),
            Some(CheckedNetworkEvent::Started { presenter: started, .. }) => {
                presenter = Some(started);
                cut.send(()).unwrap();
            }
            Some(CheckedNetworkEvent::Finished { outcome, close, .. }) => break (outcome, close),
        }
    };
    peer.join().unwrap();

    assert!(presenter.expect("the game started").shared.ended(), "the window was not told");
    assert!(
        matches!(
            &outcome,
            AttachedNetworkOutcome::Failed { phase: AttachedNetworkPhase::Session, error }
                if error.kind() == io::ErrorKind::UnexpectedEof
        ),
        "{outcome:?}"
    );
    let receipt = close.expect("a realm disconnect in play must not poison the slot");
    assert_eq!(receipt.key(), (1, 301));
    assert_eq!(receipt.kind(), NetworkCloseKind::JoinedAfterStartup);
    assert!(!network.poisoned && !network.is_active() && network.binding.is_none());
    network
        .start_checked_realm_logon_failure(2, 302, io::Error::from(io::ErrorKind::TimedOut), || {})
        .expect("the next join is admitted");
}

#[test]
fn a_disconnect_with_an_open_game_stays_unverified() {
    let sink = crate::open_game::SaveSink::new(std::env::temp_dir().join("lost-hero.d2s"));
    let open = OpenGame {
        address: Ipv4Addr::LOCALHOST,
        port: 4123,
        character: "Hero".into(),
        save: std::sync::Arc::new(vec![1]),
        sink,
    };
    assert!(matches!(session_failed(Some(&open)), Cleanup::Unverified(NetworkUnverified::Session)));
    assert!(matches!(session_failed(None), Cleanup::Complete));
}

#[test]
fn incompatible_peer_gets_no_ticket_or_classic_retry() {
    let mut protocol = PROFILE.hello().unwrap();
    let mut layout = protocol;
    assert_eq!(&protocol[..4], b"D2RX");
    protocol[6..8].copy_from_slice(&2u16.to_le_bytes());
    layout[20..24].copy_from_slice(&1u32.to_le_bytes());
    for hello in [
        vec![0xaf, 0],
        protocol.to_vec(),
        layout.to_vec(),
        Profile::new(93847, d2r::ALL_CAPABILITIES).hello().unwrap().to_vec(),
        Profile::new(95032, 0x0f).hello().unwrap().to_vec(),
    ] {
        let published = Cell::new(0);
        let err = connect(
            move |mut socket| {
                socket.write_all(&hello).unwrap();
                let mut first = [0];
                match socket.read(&mut first) {
                    Ok(0) => {}
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
                        ) => {}
                    other => panic!("unexpected client traffic on mismatch: {other:?}"),
                }
            },
            &published,
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(published.get(), 0);
    }
}
