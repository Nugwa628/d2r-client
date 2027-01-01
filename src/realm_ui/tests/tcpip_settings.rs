use super::row;
use crate::realm_ui::tcpip::{HostChoice, PORT_ID, PUBLIC_ID, bind};
use crate::realm_ui::{Cmd, Frontend, Reply, RosterTab, SelectEvent, Settings, TcpipMode};
use d2r_ui::options::store::{DOC, Store, file::FileBackend};
use d2r_ui::options::{ONLINE_SETTINGS, Options};
use serde_json::json;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

struct ConfigDir(PathBuf);

impl ConfigDir {
    fn new() -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("tcpip-settings-{}-{stamp}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn load(&self) -> Settings {
        let store = Store::load(Box::new(FileBackend::new(&self.0)), |_| None);
        assert_eq!(store.last_error, None);
        Arc::new(RwLock::new(store))
    }
}

impl Drop for ConfigDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn host_intent(mut front: Frontend) -> HostChoice {
    assert_eq!(front.select.roster(), RosterTab::Offline);
    // An unlocked second difficulty always opens the picker, regardless of the key navigation switch.
    front.reply(Reply::Characters(vec![(row("Hero").0, 1)]));
    front.on_select(SelectEvent::Play(0));
    front.resolve_play_difficulty(Some(1));
    let [
        Cmd::HostTcpip {
            character,
            difficulty: 1,
            terror_zones: false,
            public,
            port,
        },
    ] = front.outbox.as_slice()
    else {
        panic!("expected exactly one Nightmare host request");
    };
    assert_eq!(character, "Hero");
    HostChoice {
        public: *public,
        port: *port,
    }
}

#[test]
fn public_port_survives_restart_and_private_toggle_uses_ephemeral_loopback() {
    let dir = ConfigDir::new();
    let mut options = Options::new(dir.load());
    let mut front = Frontend::tcpip_from_settings(&options.store);
    assert_eq!(front.select.tcpip, Some(TcpipMode { public: false, online: false }));
    assert_eq!(front.tcpip_port, 4000);

    options.restrict_to_npc_speech();
    options.show_panel(ONLINE_SETTINGS);
    options.begin_edit();
    {
        let mut store = options.store.write().unwrap();
        assert!(store.set(PUBLIC_ID, json!(true)));
        assert!(store.set(PORT_ID, json!(4100)));
    }
    options.apply();
    assert_eq!(options.last_error, None);
    front.sync_tcpip(&options.store);
    assert_eq!(front.select.tcpip, Some(TcpipMode { public: true, online: false }));
    assert_eq!(front.tcpip_port, 4100);
    drop(options);

    let settings = dir.load();
    let public = host_intent(Frontend::tcpip_from_settings(&settings));
    assert_eq!(
        public,
        HostChoice {
            public: true,
            port: 4100
        }
    );
    assert_eq!(bind(public), SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 4100));

    front.set_tcpip_public(&settings, false);
    let private = host_intent(front);
    assert_eq!(
        private,
        HostChoice {
            public: false,
            port: 4100
        }
    );
    assert_eq!(bind(private), SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0));
    assert_eq!(HostChoice::read(&dir.load().read().unwrap()), private);
}

#[test]
fn invalid_edits_keep_the_last_choice_and_invalid_document_values_use_defaults() {
    let mut store = Store::memory();
    assert!(store.set(PUBLIC_ID, json!(true)));
    for port in [1, 65535, 4100] {
        assert!(store.set(PORT_ID, json!(port)));
        assert_eq!(HostChoice::read(&store).port, port);
    }
    let valid = HostChoice {
        public: true,
        port: 4100,
    };
    for bad in [json!(-1), json!(0), json!(65536), json!(1.5), json!("4100")] {
        assert!(!store.set(PORT_ID, bad.clone()));
        assert_eq!(HostChoice::read(&store), valid);
        let doc = json!({"options": { (PUBLIC_ID): true, (PORT_ID): bad }});
        store.write_doc(DOC, &doc.to_string()).unwrap();
        store.reload().unwrap();
        assert_eq!(
            HostChoice::read(&store),
            HostChoice {
                public: true,
                port: 4000
            }
        );
        assert!(store.set(PORT_ID, json!(4100)));
    }
    assert!(!store.set(PUBLIC_ID, json!(1)));
    assert_eq!(HostChoice::read(&store), valid);
    let doc = json!({"options": { (PUBLIC_ID): "true", (PORT_ID): 4100 }});
    store.write_doc(DOC, &doc.to_string()).unwrap();
    store.reload().unwrap();
    assert_eq!(
        HostChoice::read(&store),
        HostChoice {
            public: false,
            port: 4100
        }
    );
}

#[test]
fn opening_stage_host_rechecks_live_settings_before_send() {
    for case in ["unchanged", "public", "port", "unreadable"] {
        let dir = ConfigDir::new();
        let settings = dir.load();
        let mut f = Frontend::tcpip_from_settings(&settings);
        f.reply(Reply::Characters(vec![(row("Hero").0, 1)]));
        f.stage_entry(true, true);
        f.on_select(SelectEvent::Play(0));
        f.resolve_play_difficulty(Some(1));
        assert!(f.stage_choice.is_some());
        f.stage_entry(false, false);
        f.choice_frame_ready = true;
        match case {
            "public" => assert!(settings.write().unwrap().set(PUBLIC_ID, json!(true))),
            "port" => assert!(settings.write().unwrap().set(PORT_ID, json!(4100))),
            "unreadable" => {
                let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _guard = settings.write().unwrap();
                    panic!("simulated settings writer failure");
                }));
                assert!(poisoned.is_err() && settings.read().is_err());
            }
            _ => {}
        }
        f.sync_tcpip(&settings);
        f.flush_stage_choice();
        assert!(f.stage_choice.is_none());
        if case == "unchanged" {
            assert!(matches!(f.outbox.as_slice(), [Cmd::HostTcpip { public: false, port: 4000, difficulty: 1, .. }]));
        } else {
            assert!(f.outbox.is_empty() && f.private_play.is_none(), "{case}");
        }
    }
}
