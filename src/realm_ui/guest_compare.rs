//! Same seat, same name, same game. Only the second visit belongs to this worker.
//! The control pipe is simulated. Game sessions use the real classic client on one loopback listener.
use super::super::*;
use super::v96_save;
use crate::realm_ui::tcpip::control;
use d2_gs::d2gs::{Command, GameLogon, Session};
use d2_gs::d2gs_compression::Codebook;
use d2_gs::d2gs_messages::{ClientMessage, ServerMessage, s2c};
use d2_gs::open_game::{GREETING, return_parts, upload_parts};
use serde_json::{Value, json};
use server::{Departure, Launch, Output, Process, ShutdownOutcome};
use std::fs;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::thread;
use std::time::Instant;

const WAIT: Duration = Duration::from_secs(5);

struct Link {
    client: Session,
    peer: TcpStream,
}

impl Link {
    fn join(listener: &TcpListener, name: &str, save: &[u8]) -> Self {
        let address = listener.local_addr().unwrap();
        let logon = GameLogon {
            game_hash: 0,
            game_token: OPEN_GAME_ID,
            character_class: save[40],
            locale: 0,
            character_name: name,
        };
        let mut expected = logon.encode().unwrap().to_vec();
        for part in upload_parts(save).unwrap() {
            expected.extend(ClientMessage::SaveUpload(part).encode());
        }
        thread::scope(|scope| {
            let handshake = scope.spawn(move || {
                let deadline = Instant::now() + WAIT;
                let mut peer = loop {
                    match listener.accept() {
                        Ok((socket, from)) => {
                            assert_eq!(from.ip(), Ipv4Addr::LOCALHOST);
                            break socket;
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                            thread::sleep(Duration::from_millis(1))
                        }
                        Err(e) => panic!("fixture accept: {e}"),
                    }
                };
                peer.set_nonblocking(false).unwrap();
                peer.set_read_timeout(Some(WAIT)).unwrap();
                peer.set_write_timeout(Some(WAIT)).unwrap();
                peer.write_all(&GREETING).unwrap();
                let mut received = vec![0; expected.len()];
                peer.read_exact(&mut received).unwrap();
                assert_eq!(received, expected);
                let mut ready = ServerMessage::GameFlags(s2c::GameFlags {
                    difficulty: 0,
                    arena_flags: 0,
                    expansion: 1,
                    ladder: 0,
                })
                .encode();
                ready.push(0x00);
                let book = Codebook::default();
                peer.write_all(&book.deflate_frame(&ready).unwrap()).unwrap();
                let mut enter = [0];
                peer.read_exact(&mut enter).unwrap();
                assert_eq!(enter, [0x6b]);
                peer.write_all(&book.deflate_frame(&[0x02]).unwrap()).unwrap();
                peer
            });
            let client = Session::connect_open(address, &logon, save, WAIT).unwrap();
            client.set_read_timeout(WAIT).unwrap();
            Self {
                client,
                peer: handshake.join().unwrap(),
            }
        })
    }

    fn deliver(&mut self, packet: &[u8]) -> Vec<u8> {
        self.peer.write_all(&Codebook::default().deflate_frame(packet).unwrap()).unwrap();
        let mut raw = Vec::new();
        self.client.next_world_frame(&mut raw).unwrap().unwrap();
        assert_eq!(raw, packet);
        raw
    }

    fn image(&mut self, save: &[u8], sink: Option<&SaveSink>) {
        for part in return_parts(save) {
            let packet = ServerMessage::SavePart(part).encode();
            let raw = self.deliver(&packet);
            if let Some(sink) = sink {
                sink.frame(&raw);
            }
        }
    }
}

fn emit(out: &Sender<Output>, value: Value) {
    out.send(Output::Event(control::parse(&value.to_string()).unwrap())).unwrap();
}

struct Mock(Option<(Pipe, Receiver<Output>)>);

impl Launch for Mock {
    type P = Pipe;

    fn launch(&mut self) -> Result<(Pipe, Receiver<Output>), String> {
        let (pipe, rx) = self.0.take().expect("only one process");
        emit(
            &pipe.out,
            json!({"event":"ready","protocol":control::PROTOCOL,"server":"fixture","data":"d2r"}),
        );
        Ok((pipe, rx))
    }
}

struct Pipe {
    addr: SocketAddr,
    out: Sender<Output>,
    keeper: Receiver<Link>,
    active: Option<String>,
    done: bool,
}

impl Process for Pipe {
    fn send(&mut self, line: &str) -> io::Result<()> {
        let cmd: Value = serde_json::from_str(line).unwrap();
        let id = &cmd["id"];
        match cmd["cmd"].as_str().unwrap() {
            "host" => {
                assert_eq!(cmd["listen"], "127.0.0.1:0");
                assert!(self.active.replace(id.as_str().unwrap().to_owned()).is_none());
                emit(&self.out, json!({"event":"listening","id":id,"addr":self.addr.to_string()}));
            }
            "stop-host" => {
                assert_eq!(self.active.take().as_deref(), id.as_str());
                let mut keeper = self.keeper.try_recv().expect("the original connection remains seated");
                keeper.deliver(&[open::GAME_END]);
                let save = v96_save("Keeper", 1);
                keeper.image(&save, None);
                keeper.deliver(&[open::GAME_EXIT]);
                emit(
                    &self.out,
                    json!({"event":"save","id":id,"name":"Keeper","bytes":save.len(),"reason":"end"}),
                );
                emit(
                    &self.out,
                    json!({"event":"player","kind":"left","id":id,"seat":0,"name":"Keeper","cause":"ended"}),
                );
                emit(&self.out, json!({"event":"host-ended","id":id,"reason":"stopped"}));
            }
            "shutdown" => {
                self.done = true;
                emit(&self.out, json!({"event":"bye"}));
            }
            _ => panic!("unexpected control command"),
        }
        Ok(())
    }

    fn close_stdin(&mut self) {}
    fn try_wait(&mut self) -> io::Result<Option<i32>> {
        Ok(self.done.then_some(0))
    }
    fn kill(&mut self) -> io::Result<()> {
        panic!("mock did not shut down")
    }
}

#[test]
#[ignore = "isolated CPU loopback, one listener and three synthetic classic sessions"]
fn two_normal_leaves_reuse_the_seat_without_billing_the_guest_to_the_worker() {
    assert!(!crate::ruleset::d2r());
    let dir = std::env::temp_dir().join(format!("guest-reuse-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    // Two independent saves have the same roster name, with distinct creation times.
    let guest_dir = dir.join("guest");
    fs::create_dir(&guest_dir).unwrap();
    let guest = guest_dir.join("Hero.d2s");
    let local = dir.join("Hero.d2s");
    let local_upload = v96_save("Hero", 3);
    let mut guest_upload = local_upload.clone();
    guest_upload[48] ^= 0x40;
    let checksum = d2_save::save_header::checksum(&guest_upload);
    guest_upload[12..16].copy_from_slice(&checksum.to_le_bytes());
    fs::write(&guest, &guest_upload).unwrap();
    fs::write(&local, &local_upload).unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let (out, rx) = mpsc::channel();
    let (send_keeper, keeper) = mpsc::channel();
    let pipe = Pipe {
        addr,
        out: out.clone(),
        keeper,
        active: None,
        done: false,
    };
    let mut worker = Tcpip {
        warm: Warm::new(Mock(Some((pipe, rx))), WAIT),
        saves: Saves::In(vec![dir.clone()]),
        listed: vec![],
        returns: GameReturns::default(),
        game: None,
    };
    let spec = HostSpec {
        bind: std::net::SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
        seats: 8,
        game: GameSpec {
            name: "Reuse".into(),
            difficulty: 0,
            hardcore: false,
            classic: false,
            edition: None,
            native_creator: None,
        },
    };
    let hosted = worker.warm.host(&spec, &mut |_| {}).unwrap();
    assert_eq!(hosted.addr, addr.to_string());
    let id = hosted.id;
    let keeper_save = v96_save("Keeper", 1);
    let mut keeper = Link::join(&listener, "Keeper", &keeper_save);
    emit(
        &out,
        json!({"event":"player","kind":"joined","id":id,"seat":0,"name":"Keeper","class":"sorceress"}),
    );
    for (visit, path) in [(1u8, &guest), (2u8, &local)] {
        let upload = fs::read(path).unwrap();
        assert_eq!(&upload, if visit == 1 { &guest_upload } else { &local_upload });
        let mut hero = Link::join(&listener, "Hero", &upload);
        emit(
            &out,
            json!({"event":"player","kind":"joined","id":id,"seat":1,"name":"Hero","class":"paladin"}),
        );
        // A stale ordinary "left" would be indistinguishable after the second departure.
        assert_eq!(worker.warm.wait_departed(&id, "Hero", Duration::ZERO), Departure::Timeout);
        let sink = SaveSink::new(path.to_path_buf());
        if visit == 2 {
            let mut rows = offline_roster::saves_in([dir.clone()]);
            assert_eq!(rows.len(), 1);
            let selected = rows.pop().unwrap();
            assert_eq!(selected.row.name, "Hero");
            assert_eq!(selected.path, local);
            worker.game = Some(OpenRun {
                sink: sink.clone(),
                selected,
                hosted: Some(HostedRun {
                    id: id.clone(),
                    plan: StopPlan::PUBLIC,
                    character: "Hero".into(),
                }),
                edited: None,
            });
        }
        let mut returned = upload.clone();
        returned[52] = visit;
        let sum = d2_save::save_header::checksum(&returned);
        returned[12..16].copy_from_slice(&sum.to_le_bytes());
        hero.client.send(Command::Leave).unwrap();
        let mut leave = [0];
        hero.peer.read_exact(&mut leave).unwrap();
        assert_eq!(leave, [0x69]);
        sink.left();
        hero.image(&returned, Some(&sink));
        sink.frame(&hero.deliver(&[open::GAME_EXIT]));
        sink.end();
        assert_eq!(
            sink.report(),
            SinkReport {
                written: 1,
                after_leave: 1,
                ended: true,
                ..Default::default()
            }
        );
        assert_eq!(fs::read(path).unwrap(), returned);
        assert_eq!(fs::read(open::sibling(path, "bak")).unwrap(), upload);
        emit(
            &out,
            json!({"event":"save","id":id,"name":"Hero","bytes":returned.len(),"reason":"leave"}),
        );
        assert_eq!(worker.warm.wait_departed(&id, "Hero", Duration::ZERO), Departure::Timeout);
        emit(
            &out,
            json!({"event":"player","kind":"left","id":id,"seat":1,"name":"Hero","cause":"left"}),
        );
        assert_eq!(
            worker.warm.wait_departed(&id, "Hero", Duration::ZERO),
            Departure::Left("left".into())
        );
        drop(hero);
        keeper.image(&keeper_save, None);
        emit(
            &out,
            json!({"event":"save","id":id,"name":"Keeper","bytes":keeper_save.len(),"reason":"checkpoint"}),
        );
        assert_eq!(worker.warm.wait_departed(&id, "Keeper", Duration::ZERO), Departure::Timeout);
    }
    send_keeper.send(keeper).unwrap();
    let (notices, finished) = worker.finish();
    assert!(notices.is_empty(), "{notices:?}");
    assert!(finished.is_some());
    let log = worker.warm.game().unwrap();
    assert_eq!(log.id, id);
    assert_eq!(log.joined, ["Keeper", "Hero", "Hero"]);
    let departures: Vec<_> = log.left.iter().map(|(name, cause)| (name.as_str(), cause.as_str())).collect();
    assert_eq!(departures, [("Hero", "left"), ("Hero", "left"), ("Keeper", "ended")]);
    assert_eq!((log.saves_of("Hero"), log.local_sends("Hero", 1)), (2, 1));
    assert_eq!(log.saves_of("Keeper"), 3);
    assert_eq!(log.ended.as_deref(), Some("stopped"));
    assert_eq!(worker.warm.shutdown(WAIT), ShutdownOutcome::Bye(Some(0)));
    for path in [&guest, &local] {
        fs::remove_file(open::sibling(path, "bak")).unwrap();
        fs::remove_file(path).unwrap();
    }
    fs::remove_dir(&guest_dir).unwrap();
    fs::remove_dir(&dir).unwrap();
}
