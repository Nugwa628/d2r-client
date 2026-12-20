//! Every BNCS entry that opens its own gateway session follows the process transport policy: under QUIC-only none of
//! them dials TCP, and under the plain TCP policy the same entries do (the control that shows the sentinel can match).

use super::*;
use crate::realm_proof::{QuicSettings, with_settings_for_test};
use d2r_ui::frontend::account::Request;
use d2_transport::TransportPolicy;
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

fn quic_only() -> QuicSettings {
    QuicSettings { policy: TransportPolicy::QuicOnly, ..QuicSettings::default() }
}

/// A local TCP server that counts accepted connections and closes them at once.
struct Sentinel {
    server: String,
    accepted: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    listener: TcpListener,
    thread: Option<std::thread::JoinHandle<()>>,
}

fn sentinel() -> Sentinel {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let server = listener.local_addr().unwrap().to_string();
    let accepted = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let (count, stopping, accepting) = (accepted.clone(), stop.clone(), listener.try_clone().unwrap());
    let thread = std::thread::spawn(move || {
        while let Ok((stream, _)) = accepting.accept() {
            if stopping.load(Ordering::SeqCst) {
                break;
            }
            count.fetch_add(1, Ordering::SeqCst);
            drop(stream);
        }
    });
    Sentinel { server, accepted, stop, listener, thread: Some(thread) }
}

impl Sentinel {
    fn accepted(&self) -> usize {
        std::thread::sleep(Duration::from_millis(200));
        self.accepted.load(Ordering::SeqCst)
    }
}

impl Drop for Sentinel {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wakes the accept thread so it observes the stop flag and exits cleanly.
        let _ = std::net::TcpStream::connect(self.listener.local_addr().unwrap());
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

type Entry = (&'static str, Box<dyn Fn(&str) -> Result<(), String>>);

fn entries() -> Vec<Entry> {
    let account = |r: Request| -> Box<dyn Fn(&str) -> Result<(), String>> {
        Box::new(move |server| super::super::account::request(server, ClassicAuth::default(), &r).map(|_| ()))
    };
    vec![
        (
            "create_account",
            Box::new(|server| {
                super::super::login::create_account(server, "quicacc", "secret12".into(), "quic@example.com", ClassicAuth::default())
            }),
        ),
        ("ChangePassword", account(Request::ChangePassword { account: "quicacc".into(), old_password: "old".into(), new_password: "new".into() })),
        ("GetNewPassword", account(Request::GetNewPassword { account: "quicacc".into(), email: "quic@example.com".into() })),
        ("ChangeEmail", account(Request::ChangeEmail { account: "quicacc".into(), old_email: "a@example.com".into(), new_email: "b@example.com".into() })),
        (
            "friend_account",
            Box::new(|server| {
                super::super::create_disposable_account(server, ClassicAuth::default(), "quicfriend", "secret12").map_err(|e| e.to_string())
            }),
        ),
    ]
}

#[test]
fn no_bncs_entry_dials_tcp_under_a_quic_only_policy() {
    let sentinel = sentinel();
    for (name, entry) in entries() {
        let error = with_settings_for_test(quic_only(), || entry(&sentinel.server)).expect_err(name);
        assert!(error.contains("@strcantconnectserver") || error.contains("realm CA root") || error.contains("quic"), "{name}: {error}");
    }
    assert_eq!(sentinel.accepted(), 0, "a BNCS entry dialed TCP under quic-only");
}

#[test]
fn the_same_bncs_entries_do_dial_tcp_under_the_plain_policy() {
    let sentinel = sentinel();
    let mut dialed = 0;
    for (name, entry) in entries() {
        assert!(entry(&sentinel.server).is_err(), "{name}: the sentinel closes every session");
        dialed += 1;
        assert_eq!(sentinel.accepted(), dialed, "{name} did not reach the TCP sentinel");
    }
}

#[test]
fn the_gateway_config_applies_the_process_policy_to_every_caller() {
    let sentinel = sentinel();
    let error = with_settings_for_test(quic_only(), || gateway_config(&sentinel.server, ClassicAuth::default())).err().unwrap();
    assert!(error.to_string().contains("realm CA root") || error.to_string().contains("quic feature"), "{error}");
    let plain = gateway_config(&sentinel.server, ClassicAuth::default()).unwrap();
    assert_eq!(plain.policy, TransportPolicy::Tcp);
    assert!(plain.trust.is_none());
    #[cfg(feature = "quic")]
    assert!(plain.quic_endpoint.is_none());
    assert_eq!(sentinel.accepted(), 0, "resolving a gateway config never dials");
}

#[cfg(feature = "quic")]
#[test]
fn a_quic_only_gateway_config_carries_the_trust_and_the_shared_endpoint() {
    let identity = d2_realm_tls::EphemeralServerIdentity::generate("localhost").unwrap();
    let settings = QuicSettings { realm_roots_der: vec![identity.cert_der.as_ref().to_vec()], ..quic_only() };
    let config = with_settings_for_test(settings, || gateway_config("localhost:6112", ClassicAuth::default())).unwrap();
    assert_eq!(config.policy, TransportPolicy::QuicOnly);
    assert!(matches!(config.trust, Some(d2_transport::ServerTrust::RealmCa { .. })));
    assert!(config.quic_endpoint.is_some());
}
