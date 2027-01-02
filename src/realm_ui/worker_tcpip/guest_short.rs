//! Two local sends straddle Leave. A guest's save must never change the worker's warning.
use super::*;
use crate::realm_ui::tcpip::control;
use d2_gs::d2gs_messages::ServerMessage;
use serde_json::{Value, json};
use server::{Launch, Output, Process, ShutdownOutcome};
use std::{fs, io};

struct Replay;
struct Pipe {
    out: Sender<Output>,
    done: bool,
}

impl Pipe {
    fn emit(&self, line: Value) {
        self.out
            .send(Output::Event(control::parse(&line.to_string()).unwrap()))
            .unwrap();
    }
}

impl Launch for Replay {
    type P = Pipe;

    fn launch(&mut self) -> Result<(Pipe, Receiver<Output>), String> {
        let (out, rx) = mpsc::channel();
        let pipe = Pipe { out, done: false };
        pipe.emit(json!({"event":"ready","protocol":control::PROTOCOL,"server":"fixture","data":"d2r"}));
        Ok((pipe, rx))
    }
}

impl Process for Pipe {
    fn send(&mut self, line: &str) -> io::Result<()> {
        let cmd: Value = serde_json::from_str(line).unwrap();
        let id = &cmd["id"];
        match cmd["cmd"].as_str().unwrap() {
            "host" => {
                self.emit(json!({"event":"listening","id":id,"addr":"127.0.0.1:4123"}));
                self.emit(
                    json!({"event":"player","kind":"joined","id":id,"seat":0,"name":"Alpha","class":"sorceress"}),
                );
                self.emit(json!({"event":"player","kind":"joined","id":id,"seat":1,"name":"Beta","class":"paladin"}));
                self.emit(json!({"event":"save","id":id,"name":"Beta","bytes":816,"reason":"leave"}));
                self.emit(json!({"event":"player","kind":"left","id":id,"seat":1,"name":"Beta","cause":"left"}));
                self.emit(json!({"event":"save","id":id,"name":"Alpha","bytes":816,"reason":"checkpoint"}));
                // Alpha now leaves voluntarily. Both cases have the same control history.
                self.emit(json!({"event":"save","id":id,"name":"Alpha","bytes":816,"reason":"leave"}));
                self.emit(json!({"event":"player","kind":"left","id":id,"seat":0,"name":"Alpha","cause":"left"}));
                self.emit(json!({"event":"host-ended","id":id,"reason":"last-player-left"}));
            }
            "shutdown" => {
                self.done = true;
                self.emit(json!({"event":"bye"}));
            }
            other => panic!("unexpected command {other}"),
        }
        Ok(())
    }

    fn close_stdin(&mut self) {}
    fn try_wait(&mut self) -> io::Result<Option<i32>> {
        Ok(self.done.then_some(0))
    }
    fn kill(&mut self) -> io::Result<()> {
        panic!("host should have ended normally")
    }
}

fn alpha(timestamp: u32) -> Vec<u8> {
    let mut image = live::v96_save("Alpha", 1);
    image[0x88..0xa8].fill(0xff); // Empty equipment, no installed tables needed.
    image[0x30..0x34].copy_from_slice(&timestamp.to_le_bytes());
    let checksum = d2_save::save_header::checksum(&image);
    image[12..16].copy_from_slice(&checksum.to_le_bytes());
    image
}

fn deliver(sink: &SaveSink, timestamp: u32) -> Vec<u8> {
    let image = alpha(timestamp);
    for part in d2_gs::open_game::return_parts(&image) {
        sink.frame(&ServerMessage::SavePart(part).encode());
    }
    image
}

fn check_return(deliver_leave: bool) {
    offline_roster::create_scan::Roots::with_test_snapshot(false, |root, _, _| {
        let dir = root.directory().to_owned();
        drop(root);
        let path = dir.join("Alpha.d2s");
        let upload = alpha(946_684_800);
        assert_eq!(upload.len(), 816);
        fs::write(&path, &upload).unwrap();
        let saves = Saves::In(vec![dir]);
        let listed = saves.read();
        let [selected] = listed.as_slice() else {
            panic!("expected only Alpha")
        };
        let selected = selected.clone();
        let sink = SaveSink::for_upload(path.clone(), &upload);
        let mut worker = Tcpip {
            warm: Warm::new(Replay, Duration::from_secs(2)),
            saves,
            listed,
            returns: GameReturns::default(),
            game: None,
        };
        let spec = HostSpec {
            bind: "127.0.0.1:0".parse().unwrap(),
            seats: 8,
            game: GameSpec {
                name: "Test".into(),
                difficulty: 0,
                hardcore: false,
                classic: false,
                edition: None,
                native_creator: None,
            },
        };
        let host = worker.warm.host(&spec, &mut |_| {}).unwrap();
        let reservation = worker.returns.reserve(ReturnTo::CharacterSelect).unwrap();
        let generation = worker.returns.handoff(reservation);
        worker.game = Some(OpenRun {
            sink: sink.clone(),
            hosted: Some(HostedRun {
                id: host.id.clone(),
                plan: StopPlan::PUBLIC,
                character: selected.row.name.clone(),
            }),
            edited: None,
            selected,
        });

        let checkpoint = deliver(&sink, 946_684_801);
        assert_eq!(
            sink.report(),
            SinkReport {
                written: 1,
                ..Default::default()
            }
        );
        sink.left();
        let final_image = deliver_leave.then(|| deliver(&sink, 946_684_802));
        sink.frame(&[open::GAME_EXIT]);
        // A wholly absent return leaves no partial transfer error. Only the worker
        // can detect the missing write from the host's two sends for Alpha.
        let after_leave = u32::from(deliver_leave);
        assert_eq!(
            sink.report(),
            SinkReport {
                written: 1 + after_leave,
                after_leave,
                ended: true,
                ..Default::default()
            }
        );

        let (tx, rx) = mpsc::channel();
        worker.game_ended(generation, &tx);
        worker.game_ended(generation, &tx);
        assert!(
            matches!(rx.try_recv(), Ok(Reply::GameReturned(r)) if r.key() == (generation, ReturnTo::CharacterSelect))
        );
        if !deliver_leave {
            assert!(matches!(rx.try_recv(), Ok(Reply::Error(e)) if e ==
                "The character's save was not fully written back: The server sent 2 saves for Alpha and the client wrote 1."));
        }
        assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        let log = worker.warm.game().unwrap();
        assert_eq!(log.id, host.id);
        assert_eq!((log.saves_of("Alpha"), log.saves_of("Beta")), (2, 1));
        assert_eq!(log.ended.as_deref(), Some("last-player-left"));
        let (primary, backup) = match final_image {
            Some(image) => (image, checkpoint),
            None => (checkpoint, upload),
        };
        assert_eq!(fs::read(&path).unwrap(), primary);
        assert_eq!(fs::read(open::sibling(&path, "bak")).unwrap(), backup);
        assert_eq!(
            worker.warm.shutdown(Duration::from_secs(2)),
            ShutdownOutcome::Bye(Some(0))
        );
    });
}

#[test]
fn guest_departure_checkpoint_and_leave_need_no_warning() {
    check_return(true);
}

#[test]
fn guest_departure_checkpoint_without_leave_warns_once() {
    check_return(false);
}
