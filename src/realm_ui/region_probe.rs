//! Background `d2-ping/1` region latency prober for multi-region QUIC realms.

use std::io;
use std::time::Duration;

/// Maps a `d2-ping/1` outcome to display/Auto-sort ms; `PermissionDenied` (TLS CRYPTO_ERROR after 1-RTT server cert flight) uses elapsed wall time strictly for unauthenticated latency ranking, never for gateway or game dials.
#[cfg_attr(not(any(feature = "quic", test)), allow(dead_code))]
pub(crate) fn classify_ping_result(result: io::Result<Duration>, elapsed: Duration) -> Option<u16> {
    let duration = match result {
        Ok(rtt) => rtt,
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => elapsed,
        Err(_) => return None,
    };
    Some(duration.as_millis().clamp(1, u128::from(u16::MAX)) as u16)
}

#[cfg(feature = "quic")]
mod imp {
    use std::collections::BTreeMap;
    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    use d2_bnet::session::Config;
    use d2_transport::ServerTrust;
    use d2_transport::quic::{PingClient, QuicEndpoint};

    const PROBE_TIMEOUT: Duration = Duration::from_millis(800);
    const REFRESH_INTERVAL: Duration = Duration::from_secs(30);
    const MAX_CONCURRENT_PROBES: usize = 6;

    enum ProbeCmd {
        Targets(u64, Vec<(String, Vec<SocketAddr>)>),
        SetPaused(bool),
        Stop,
    }

    struct Running {
        cmd_tx: Sender<ProbeCmd>,
        result_rx: Receiver<(u64, BTreeMap<String, u16>)>,
        thread: Option<JoinHandle<()>>,
    }

    /// Probes `RegionBucket.probe_addrs` on a background thread using `d2-ping/1` without blocking UI or MCP I/O.
    pub struct RegionProber {
        endpoint: Option<Arc<QuicEndpoint>>,
        trust: Option<ServerTrust>,
        allow_quic: bool,
        targets: Vec<(String, Vec<SocketAddr>)>,
        generation: u64,
        paused: bool,
        awaiting_pass: bool,
        running: Option<Running>,
    }

    impl RegionProber {
        pub fn from_config(config: &Config) -> Self {
            Self {
                endpoint: config.quic_endpoint.clone(),
                trust: config.trust.clone(),
                allow_quic: config.policy.allows_quic(),
                targets: Vec::new(),
                generation: 0,
                paused: false,
                awaiting_pass: false,
                running: None,
            }
        }

        fn ensure_started(&mut self) {
            if self.running.is_some() || !self.allow_quic {
                return;
            }
            let Some(trust) = self.trust.clone() else {
                return;
            };
            let endpoint = match self.endpoint.clone() {
                Some(ep) => ep,
                None => match QuicEndpoint::client_default() {
                    Ok(ep) => {
                        self.endpoint = Some(Arc::clone(&ep));
                        ep
                    }
                    Err(_) => return,
                },
            };
            let Ok(client) = PingClient::new(endpoint) else {
                return;
            };
            let (cmd_tx, cmd_rx) = mpsc::channel();
            let (result_tx, result_rx) = mpsc::channel();
            let Ok(thread) = thread::Builder::new()
                .name("region probe".into())
                .spawn(move || probe_loop(client, trust, cmd_rx, result_tx))
            else {
                return;
            };
            if self.paused {
                let _ = cmd_tx.send(ProbeCmd::SetPaused(true));
            }
            self.running = Some(Running { cmd_tx, result_rx, thread: Some(thread) });
        }

        pub fn set_targets(&mut self, targets: Vec<(String, Vec<SocketAddr>)>) {
            if self.targets == targets {
                return;
            }
            self.targets = targets;
            self.generation = self.generation.wrapping_add(1);
            if !self.targets.is_empty() {
                self.ensure_started();
            }
            self.awaiting_pass = !self.targets.is_empty();
            if let Some(running) = &self.running {
                // Stale passes from earlier target sets are also filtered by generation in poll/wait.
                running.result_rx.try_iter().for_each(drop);
                let _ = running.cmd_tx.send(ProbeCmd::Targets(self.generation, self.targets.clone()));
            }
        }

        pub fn set_paused(&mut self, paused: bool) {
            if self.paused == paused {
                return;
            }
            self.paused = paused;
            if let Some(running) = &self.running {
                let _ = running.cmd_tx.send(ProbeCmd::SetPaused(paused));
            }
        }

        pub fn poll(&mut self) -> Option<BTreeMap<String, u16>> {
            let expected = self.generation;
            let result = self
                .running
                .as_ref()?
                .result_rx
                .try_iter()
                .filter_map(|(pass_gen, rtts)| (pass_gen == expected).then_some(rtts))
                .last();
            self.awaiting_pass &= result.is_none();
            result
        }

        /// Blocks up to `timeout` for the first pass over the current targets; returns at once if none is due.
        pub fn wait_for_result(&mut self, timeout: Duration) -> Option<BTreeMap<String, u16>> {
            if self.paused || !self.awaiting_pass {
                return None;
            }
            let expected = self.generation;
            let deadline = Instant::now() + timeout;
            let rx = &self.running.as_ref()?.result_rx;
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let received = if remaining.is_zero() {
                    rx.try_recv().ok()?
                } else {
                    rx.recv_timeout(remaining).ok()?
                };
                if received.0 == expected {
                    self.awaiting_pass = false;
                    return Some(received.1);
                }
            }
        }

        #[cfg(test)]
        pub(super) fn with_test_channel(
            generation: u64,
            awaiting_pass: bool,
        ) -> (Self, Sender<(u64, BTreeMap<String, u16>)>) {
            let (cmd_tx, _cmd_rx) = mpsc::channel();
            let (result_tx, result_rx) = mpsc::channel();
            let prober = Self {
                endpoint: None,
                trust: None,
                allow_quic: true,
                targets: Vec::new(),
                generation,
                paused: false,
                awaiting_pass,
                running: Some(Running { cmd_tx, result_rx, thread: None }),
            };
            (prober, result_tx)
        }

        #[cfg(test)]
        pub(super) fn awaiting_pass(&self) -> bool {
            self.awaiting_pass
        }

        pub fn stop(&mut self) {
            if let Some(mut running) = self.running.take() {
                let _ = running.cmd_tx.send(ProbeCmd::Stop);
                if let Some(handle) = running.thread.take() {
                    let _ = handle.join();
                }
            }
        }
    }

    impl Drop for RegionProber {
        fn drop(&mut self) {
            self.stop();
        }
    }

    /// Runs one `d2-ping/1` probe against `addr` under `trust`; never weakens TLS trust or reuses this path for real gateway/game dials.
    pub(super) fn probe_addr(client: &PingClient, addr: SocketAddr, trust: &ServerTrust, timeout: Duration) -> Option<u16> {
        let start = Instant::now();
        let result = client.ping(addr, trust, timeout);
        super::classify_ping_result(result, start.elapsed())
    }

    fn apply_cmd(
        cmd: ProbeCmd,
        targets: &mut Vec<(String, Vec<SocketAddr>)>,
        generation: &mut u64,
        paused: &mut bool,
        next_probe: &mut Option<Instant>,
        stop: &mut bool,
    ) -> bool {
        match cmd {
            ProbeCmd::Stop => {
                *stop = true;
                true
            }
            ProbeCmd::SetPaused(p) => {
                let resuming = *paused && !p;
                *paused = p;
                if resuming && !targets.is_empty() && next_probe.is_none_or(|t| t <= Instant::now()) {
                    *next_probe = Some(Instant::now());
                }
                false
            }
            ProbeCmd::Targets(pass_gen, next) => {
                if pass_gen != *generation || next != *targets {
                    *generation = pass_gen;
                    *targets = next;
                    *next_probe = (!targets.is_empty()).then(Instant::now);
                    return true;
                }
                false
            }
        }
    }

    fn drain_cmds(
        cmd_rx: &Receiver<ProbeCmd>,
        targets: &mut Vec<(String, Vec<SocketAddr>)>,
        generation: &mut u64,
        paused: &mut bool,
        next_probe: &mut Option<Instant>,
        stop: &mut bool,
    ) -> bool {
        let mut interrupted = false;
        loop {
            match cmd_rx.try_recv() {
                Ok(cmd) => {
                    interrupted |= apply_cmd(cmd, targets, generation, paused, next_probe, stop);
                    if *stop {
                        return true;
                    }
                }
                Err(TryRecvError::Empty) => return interrupted,
                Err(TryRecvError::Disconnected) => {
                    *stop = true;
                    return true;
                }
            }
        }
    }

    fn probe_loop(
        client: PingClient,
        trust: ServerTrust,
        cmd_rx: Receiver<ProbeCmd>,
        result_tx: Sender<(u64, BTreeMap<String, u16>)>,
    ) {
        let mut targets: Vec<(String, Vec<SocketAddr>)> = Vec::new();
        let mut generation: u64 = 0;
        let mut paused = false;
        let mut next_probe: Option<Instant> = None;
        let mut stop = false;

        while !stop {
            let cmd = match (paused || targets.is_empty(), next_probe) {
                (true, _) | (_, None) => match cmd_rx.recv() {
                    Ok(cmd) => Some(cmd),
                    Err(_) => return,
                },
                (false, Some(deadline)) => {
                    let wait = deadline.saturating_duration_since(Instant::now());
                    if wait.is_zero() {
                        None
                    } else {
                        match cmd_rx.recv_timeout(wait) {
                            Ok(cmd) => Some(cmd),
                            Err(RecvTimeoutError::Timeout) => None,
                            Err(RecvTimeoutError::Disconnected) => return,
                        }
                    }
                }
            };
            if let Some(first) = cmd {
                apply_cmd(first, &mut targets, &mut generation, &mut paused, &mut next_probe, &mut stop);
                if stop {
                    return;
                }
                drain_cmds(&cmd_rx, &mut targets, &mut generation, &mut paused, &mut next_probe, &mut stop);
                continue;
            }
            if paused || targets.is_empty() {
                continue;
            }

            let pass_generation = generation;
            let snapshot = targets.clone();
            let mut unique_addrs = Vec::new();
            for (_, addrs) in &snapshot {
                for &addr in addrs {
                    if !unique_addrs.contains(&addr) {
                        unique_addrs.push(addr);
                    }
                }
            }
            let mut by_addr: BTreeMap<SocketAddr, u16> = BTreeMap::new();
            let mut interrupted = false;
            for chunk in unique_addrs.chunks(MAX_CONCURRENT_PROBES) {
                // A pause stops further probes; a pass whose probes are all sent is still reported.
                if drain_cmds(&cmd_rx, &mut targets, &mut generation, &mut paused, &mut next_probe, &mut stop) || paused {
                    interrupted = true;
                    break;
                }
                if chunk.len() == 1 {
                    let addr = chunk[0];
                    if let Some(ms) = probe_addr(&client, addr, &trust, PROBE_TIMEOUT) {
                        by_addr.insert(addr, ms);
                    }
                } else {
                    let client_ref = &client;
                    let trust_ref = &trust;
                    thread::scope(|scope| {
                        let handles: Vec<_> = chunk
                            .iter()
                            .map(|&addr| {
                                scope.spawn(move || (addr, probe_addr(client_ref, addr, trust_ref, PROBE_TIMEOUT)))
                            })
                            .collect();
                        for handle in handles {
                            if let Ok((addr, Some(ms))) = handle.join() {
                                by_addr.insert(addr, ms);
                            }
                        }
                    });
                }
            }
            if stop {
                return;
            }
            if interrupted || drain_cmds(&cmd_rx, &mut targets, &mut generation, &mut paused, &mut next_probe, &mut stop) {
                continue;
            }

            let mut per_region = BTreeMap::new();
            for (region_id, addrs) in &snapshot {
                if let Some(min_ms) = addrs.iter().filter_map(|a| by_addr.get(a).copied()).min() {
                    per_region.insert(region_id.clone(), min_ms);
                }
            }
            if result_tx.send((pass_generation, per_region)).is_err() {
                return;
            }
            next_probe = Some(Instant::now() + REFRESH_INTERVAL);
        }
    }
}

#[cfg(not(feature = "quic"))]
mod imp {
    use std::collections::BTreeMap;
    use std::net::SocketAddr;
    use std::time::Duration;

    use d2_bnet::session::Config;

    #[derive(Default)]
    pub struct RegionProber;

    impl RegionProber {
        pub fn from_config(_: &Config) -> Self {
            Self
        }

        pub fn set_targets(&mut self, _: Vec<(String, Vec<SocketAddr>)>) {}

        pub fn set_paused(&mut self, _: bool) {}

        pub fn poll(&mut self) -> Option<BTreeMap<String, u16>> {
            None
        }

        pub fn wait_for_result(&mut self, _: Duration) -> Option<BTreeMap<String, u16>> {
            None
        }

        #[allow(dead_code)]
        pub fn stop(&mut self) {}
    }
}

pub(super) use imp::RegionProber;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_ping_result_accepts_ok_and_permission_denied_only() {
        assert_eq!(classify_ping_result(Ok(Duration::from_millis(25)), Duration::from_millis(90)), Some(25));
        assert_eq!(classify_ping_result(Ok(Duration::from_micros(250)), Duration::from_millis(2)), Some(1));
        assert_eq!(classify_ping_result(Ok(Duration::from_secs(120)), Duration::from_millis(5)), Some(u16::MAX));

        let crypto_err = io::Error::new(io::ErrorKind::PermissionDenied, "QUIC connection: crypto error");
        assert_eq!(classify_ping_result(Err(crypto_err), Duration::from_millis(42)), Some(42));

        let fast_crypto_err = io::Error::new(io::ErrorKind::PermissionDenied, "QUIC connection: crypto error");
        assert_eq!(classify_ping_result(Err(fast_crypto_err), Duration::from_micros(300)), Some(1));

        for kind in [
            io::ErrorKind::TimedOut,
            io::ErrorKind::ConnectionRefused,
            io::ErrorKind::InvalidInput,
            io::ErrorKind::ConnectionAborted,
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::Other,
        ] {
            let err = io::Error::new(kind, "failed");
            assert_eq!(classify_ping_result(Err(err), Duration::from_millis(15)), None, "kind={kind:?}");
        }
    }

    #[cfg(feature = "quic")]
    #[test]
    fn loopback_ping_measures_trusted_and_self_signed_nodes_and_ignores_silent_udp() {
        use std::net::UdpSocket;
        use std::sync::Arc;
        use std::time::Instant;

        use d2_bnet::session::Config;
        use d2_transport::quic::{ALPN_GS, ALPN_PING, Identity, PingClient, QuicEndpoint, ServerEndpointConfig};
        use d2_transport::{ServerTrust, TransportPolicy};

        let identity = Identity::generate_self_signed(&["localhost".to_owned()]).unwrap();
        let server_fp = identity.fingerprint();
        let server_cfg = ServerEndpointConfig::new(
            "127.0.0.1:0".parse().unwrap(),
            identity,
            vec![ALPN_GS.to_vec(), ALPN_PING.to_vec()],
        );
        let (server_ep, _listener) = QuicEndpoint::server(server_cfg).unwrap();
        let server_addr = server_ep.local_addr().unwrap();

        let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
        let silent_addr = silent.local_addr().unwrap();

        let client_ep = QuicEndpoint::client_default().unwrap();
        let ping_client = PingClient::new(Arc::clone(&client_ep)).unwrap();

        let trusted = ServerTrust::Pinned { fingerprint: server_fp };
        let trusted_ms = imp::probe_addr(&ping_client, server_addr, &trusted, Duration::from_millis(800));
        assert!(trusted_ms.is_some_and(|ms| ms >= 1 && ms < 800), "trusted ping={trusted_ms:?}");

        let mismatched = ServerTrust::Pinned { fingerprint: [0xEE; 32] };
        let raw_err = ping_client.ping(server_addr, &mismatched, Duration::from_millis(800)).unwrap_err();
        assert_eq!(raw_err.kind(), io::ErrorKind::PermissionDenied);
        let self_signed_ms = imp::probe_addr(&ping_client, server_addr, &mismatched, Duration::from_millis(800));
        assert!(self_signed_ms.is_some_and(|ms| ms >= 1 && ms < 800), "self-signed ping={self_signed_ms:?}");

        let silent_ms = imp::probe_addr(&ping_client, silent_addr, &trusted, Duration::from_millis(200));
        assert_eq!(silent_ms, None);

        let mut config = Config::new(server_addr);
        config.policy = TransportPolicy::QuicOnly;
        config.trust = Some(mismatched);
        config.quic_endpoint = Some(Arc::clone(&client_ep));
        let mut prober = RegionProber::from_config(&config);
        prober.set_targets(vec![
            ("us-east".into(), vec![silent_addr, server_addr]),
            ("dead-region".into(), vec![silent_addr]),
        ]);
        let deadline = Instant::now() + Duration::from_secs(5);
        let measured = loop {
            if let Some(rtts) = prober.poll() {
                break rtts;
            }
            assert!(Instant::now() < deadline, "timed out waiting for background region probe");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(measured.get("us-east").is_some_and(|&ms| ms >= 1 && ms < 800), "{measured:?}");
        assert!(!measured.contains_key("dead-region"), "{measured:?}");

        prober.set_paused(true);
        prober.stop();
        server_ep.close();
    }

    #[cfg(feature = "quic")]
    #[test]
    fn stale_generation_results_are_discarded_and_preserve_wait_deadline() {
        use std::collections::BTreeMap;
        use std::time::Instant;

        let stale = BTreeMap::from([("eu-fi".to_owned(), 250u16)]);
        let fresh = BTreeMap::from([("jp-ok".to_owned(), 4u16), ("eu-fi".to_owned(), 240u16)]);

        // Poll discards a stale-generation result and keeps awaiting_pass armed.
        let (mut prober, tx) = RegionProber::with_test_channel(2, true);
        tx.send((1, stale.clone())).unwrap();
        assert_eq!(prober.poll(), None);
        assert!(prober.awaiting_pass(), "stale poll result must not clear awaiting_pass");

        // wait_for_result discards a stale result that arrived after set_targets and waits for the current generation.
        tx.send((1, stale.clone())).unwrap();
        let tx_fresh = tx.clone();
        let fresh_copy = fresh.clone();
        let producer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            let _ = tx_fresh.send((2, fresh_copy));
        });
        let got = prober.wait_for_result(Duration::from_millis(500));
        producer.join().unwrap();
        assert_eq!(got, Some(fresh));
        assert!(!prober.awaiting_pass(), "matching generation result must clear awaiting_pass");

        // When only stale results arrive, wait_for_result preserves the original deadline and does not clear awaiting_pass.
        let (mut prober, tx) = RegionProber::with_test_channel(5, true);
        let tx_stale = tx.clone();
        let stale_copy = stale.clone();
        let spammer = std::thread::spawn(move || {
            for _ in 0..3 {
                let _ = tx_stale.send((4, stale_copy.clone()));
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let started = Instant::now();
        let got = prober.wait_for_result(Duration::from_millis(80));
        let elapsed = started.elapsed();
        spammer.join().unwrap();
        assert_eq!(got, None);
        assert!(prober.awaiting_pass());
        assert!(elapsed < Duration::from_millis(400), "stale messages must not reset wait deadline (took {elapsed:?})");
    }
}
