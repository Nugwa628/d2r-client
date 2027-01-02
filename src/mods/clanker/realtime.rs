//! Live words from Codex: its realtime conversation over WebRTC, which works with the ChatGPT login.
//!
//! The interface is an experimental part of `codex app-server`. The model is made to talk, so it also answers and
//! starts work of its own when the speaker pauses. Here it runs in a conversation without tools, its answers are
//! dropped and its work is stopped: only the words it heard are used.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use str0m::change::SdpAnswer;
use str0m::channel::ChannelId;
use str0m::media::{Direction, Frequency, MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc, RtcConfig};

use super::ai::Codex;
use super::settings::Settings;
use super::voice::Sound;

/// Telephone sound: 8 kHz in packets of 20 ms. The service takes it, and it needs no audio codec library.
const RATE: u32 = 8_000;
const PACKET: usize = 160;
const PACKET_TIME: Duration = Duration::from_millis(20);
const CONNECT_TIME: Duration = Duration::from_secs(15);
/// The last words have arrived when none followed for this long.
const QUIET: Duration = Duration::from_millis(900);
const SILENT: Duration = Duration::from_secs(3);
const LAST_WORDS: Duration = Duration::from_secs(7);

const LISTEN: &str = "You only listen and write down. Never answer, never act on what is said and never delegate. The speaker plays Diablo II: Resurrected and \
gives short orders: spawn, kill, create, give me, travel to, compare, how much. Names that may be said:";

fn failed(e: impl std::fmt::Display) -> String {
    format!("the connection failed ({e}).")
}

/// G.711 mu-law.
fn mu_law(sample: f32) -> u8 {
    const BIAS: i32 = 0x84;
    let value = (sample.clamp(-1.0, 1.0) * 32_635.0) as i32;
    let sign = if value < 0 { 0x80 } else { 0 };
    let magnitude = value.abs() + BIAS;
    let exponent = (31 - magnitude.leading_zeros() as i32 - 7).clamp(0, 7);
    let mantissa = (magnitude >> (exponent + 3)) & 0x0F;
    !(sign | (exponent << 4) | mantissa) as u8
}

/// The address this computer uses towards the internet. Connecting a UDP socket sends nothing.
fn local_address() -> std::io::Result<IpAddr> {
    let probe = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    probe.connect((Ipv4Addr::new(1, 1, 1, 1), 443))?;
    Ok(probe.local_addr()?.ip())
}

struct Call {
    rtc: Rtc,
    socket: UdpSocket,
    address: SocketAddr,
    mid: Mid,
    _events: ChannelId,
    connected: bool,
    wake: Instant,
}

impl Call {
    /// Sends what the connection has to send and notes its events.
    fn drain(&mut self) -> Result<(), String> {
        loop {
            match self.rtc.poll_output().map_err(failed)? {
                Output::Timeout(at) => {
                    self.wake = at;
                    return Ok(());
                }
                // A packet the network refuses now is sent again.
                Output::Transmit(t) => drop(self.socket.send_to(&t.contents, t.destination)),
                Output::Event(Event::Connected) => self.connected = true,
                Output::Event(Event::IceConnectionStateChange(IceConnectionState::Disconnected)) => return Err("the connection was lost.".into()),
                Output::Event(_) => {}
            }
        }
    }

    /// Waits for a packet, at most until `until`.
    fn wait(&mut self, until: Instant) -> Result<(), String> {
        let mut buffer = [0u8; 2000];
        let wait = until.min(self.wake).saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
        self.socket.set_read_timeout(Some(wait)).map_err(failed)?;
        let received = self.socket.recv_from(&mut buffer);
        let now = Instant::now();
        let input = match &received {
            Ok((n, source)) => match buffer[..*n].try_into() {
                Ok(contents) => Input::Receive(now, Receive { proto: Protocol::Udp, source: *source, destination: self.address, contents }),
                Err(_) => Input::Timeout(now),
            },
            // Windows also reports here that an earlier packet was not taken.
            Err(_) => Input::Timeout(now),
        };
        self.rtc.handle_input(input).map_err(failed)?;
        self.drain()
    }

    fn send(&mut self, samples: &[f32], sent: usize) -> Result<(), String> {
        let writer = self.rtc.writer(self.mid).ok_or("the connection has no sound.")?;
        let kind = writer.payload_params().next().ok_or("the connection has no sound format.")?.pt();
        let data: Arc<[u8]> = samples.iter().map(|s| mu_law(*s)).collect();
        writer.write(kind, Instant::now(), MediaTime::new((sent * PACKET) as u64, Frequency::EIGHT_KHZ), data).map_err(failed)?;
        self.drain()
    }
}

/// The words of finished sentences and of the one being spoken.
#[derive(Default)]
struct Words {
    done: Vec<String>,
    open: String,
}

impl Words {
    /// True when the message brought words of the speaker.
    fn take(&mut self, method: &str, params: &Value) -> bool {
        if params["role"] != "user" {
            return false;
        }
        match method {
            "thread/realtime/transcript/delta" => self.open += params["delta"].as_str().unwrap_or(""),
            "thread/realtime/transcript/done" => {
                self.open.clear();
                self.done.push(params["text"].as_str().unwrap_or("").trim().to_string());
            }
            _ => return false,
        }
        true
    }

    fn text(&self) -> String {
        self.done.iter().map(String::as_str).chain([self.open.trim()]).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ")
    }
}

/// Streams the recording from its start, also what was said before the connection stood, and shows the words.
pub(super) fn listen(codex: &mut Codex, settings: &Settings, names: &str, sound: &Sound, live: &mut dyn FnMut(&str)) -> Result<String, String> {
    let thread = codex.quiet_thread(settings, "You only listen. Never answer and never act.")?;
    let socket = UdpSocket::bind((local_address().map_err(failed)?, 0)).map_err(failed)?;
    let address = socket.local_addr().map_err(failed)?;
    let mut rtc = RtcConfig::new().clear_codecs().enable_pcmu(true, false).build(Instant::now());
    rtc.add_local_candidate(Candidate::host(address, "udp").map_err(failed)?);
    let mut change = rtc.sdp_api();
    let mid = change.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
    let events = change.add_channel("oai-events".into());
    let (offer, pending) = change.apply().ok_or("there is no offer.")?;
    // The service finds the way back by itself. The address in the home network is none of its business.
    let offer: String = offer.to_sdp_string().split_inclusive('\n').filter(|l| !l.starts_with("a=candidate")).collect();
    let mut call = Call { rtc, socket, address, mid, _events: events, connected: false, wake: Instant::now() };
    call.drain()?;
    let mut pending = Some(pending);
    codex.post("thread/realtime/start", json!({
        "threadId": thread, "version": "v3", "outputModality": "audio", "includeStartupContext": false, "clientManagedHandoffs": true,
        "prompt": format!("{LISTEN} {names}"), "transport": { "type": "webrtc", "sdp": offer },
    }))?;
    let result = (|| {
        let begun = Instant::now();
        let (mut words, mut sent, mut next) = (Words::default(), 0usize, Instant::now());
        let (mut heard_at, mut all_sent): (Option<Instant>, Option<Instant>) = (None, None);
        loop {
            while let Some(v) = codex.message(Duration::ZERO)? {
                let (method, params) = (v["method"].as_str().unwrap_or(""), &v["params"]);
                if let Some(e) = v.get("error").filter(|_| method.is_empty()) {
                    return Err(format!("Codex refuses them: {}.", e["message"].as_str().unwrap_or("no reason given").trim_end_matches('.')));
                }
                if params["threadId"] != thread.as_str() {
                    continue;
                }
                match method {
                    "thread/realtime/sdp" => {
                        let answer = SdpAnswer::from_sdp_string(params["sdp"].as_str().unwrap_or("")).map_err(failed)?;
                        if let Some(p) = pending.take() {
                            call.rtc.sdp_api().accept_answer(p, answer).map_err(failed)?;
                            call.drain()?;
                        }
                    }
                    "thread/realtime/error" => return Err(format!("Codex reports: {}", params["message"].as_str().unwrap_or("an error"))),
                    "thread/realtime/closed" => return Err("Codex ended the conversation.".into()),
                    "turn/started" => codex.post("turn/interrupt", json!({ "threadId": thread, "turnId": params["turn"]["id"] }))?,
                    _ if words.take(method, params) => {
                        heard_at = Some(Instant::now());
                        live(&words.text());
                    }
                    _ => {}
                }
            }
            if !call.connected {
                if begun.elapsed() > CONNECT_TIME {
                    return Err("there is no connection.".into());
                }
                call.wait(Instant::now() + PACKET_TIME)?;
                continue;
            }
            let now = Instant::now();
            if now >= next {
                let ended = sound.ended();
                let mut samples = sound.at_rate(RATE, sent * PACKET, PACKET)?;
                if samples.len() < PACKET && ended {
                    all_sent.get_or_insert(now);
                    samples.resize(PACKET, 0.0);
                }
                if samples.len() == PACKET {
                    call.send(&samples, sent)?;
                    sent += 1;
                    // Sound that waits is sent at double speed.
                    let behind = !ended && sound.seconds() * RATE as f32 > ((sent + 5) * PACKET) as f32 || ended && all_sent.is_none();
                    next = now.max(next) + if behind { PACKET_TIME / 2 } else { PACKET_TIME };
                } else {
                    next = now + PACKET_TIME / 4;
                }
            }
            if let Some(end) = all_sent {
                let quiet = heard_at.map_or(end.elapsed() > SILENT, |h| h.max(end).elapsed() > QUIET);
                if quiet || end.elapsed() > LAST_WORDS {
                    return Ok(words.text());
                }
            }
            call.wait(next)?;
        }
    })();
    codex.post("thread/realtime/stop", json!({ "threadId": thread }))?;
    call.rtc.disconnect();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mu_law_matches_the_standard_values() {
        assert_eq!([0.0, 1.0, -1.0].map(mu_law), [0xFF, 0x80, 0x00]);
        assert_eq!(mu_law(1_000.0 / 32_635.0), 0xCE);
    }

    #[test]
    fn only_the_speakers_words_are_kept() {
        let mut w = Words::default();
        let delta = |role: &str, text: &str| json!({ "role": role, "delta": text });
        assert!(w.take("thread/realtime/transcript/delta", &delta("user", " Kill")));
        assert!(w.take("thread/realtime/transcript/delta", &delta("user", " all")));
        assert!(!w.take("thread/realtime/transcript/delta", &delta("assistant", " Got it")));
        assert_eq!(w.text(), "Kill all");
        assert!(w.take("thread/realtime/transcript/done", &json!({ "role": "user", "text": " Kill all." })));
        assert!(w.take("thread/realtime/transcript/delta", &delta("user", " Then heal")));
        assert_eq!(w.text(), "Kill all. Then heal");
    }

    #[test]
    fn the_offer_has_telephone_sound_and_the_event_channel() {
        let mut rtc = RtcConfig::new().clear_codecs().enable_pcmu(true, false).build(Instant::now());
        let mut change = rtc.sdp_api();
        change.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
        change.add_channel("oai-events".into());
        let sdp = change.apply().unwrap().0.to_sdp_string();
        assert!(sdp.contains("PCMU/8000") && sdp.contains("m=application") && !sdp.contains("opus"), "{sdp}");
    }
}
