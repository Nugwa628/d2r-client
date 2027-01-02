//! Push to talk: records the default microphone. The recording can be read while it runs, for live words.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// The rate speech models use.
pub const RATE: u32 = 16_000;
const LONGEST: Duration = Duration::from_secs(60);
const SHORTEST: f32 = 0.3;
/// Below this peak the recording is silence.
const QUIET: f32 = 0.004;

#[derive(Default)]
struct Taken {
    samples: Vec<f32>,
    rate: u32,
    peak: f32,
    ended: bool,
    cancelled: bool,
    failed: Option<String>,
}

/// The sound of one recording so far.
#[derive(Default)]
pub struct Sound(Mutex<Taken>);

impl Sound {
    fn lock(&self) -> MutexGuard<'_, Taken> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn push(&self, samples: impl Iterator<Item = f32>) {
        let mut s = self.lock();
        if s.cancelled || s.samples.len() >= LONGEST.as_secs() as usize * s.rate as usize {
            return;
        }
        for v in samples {
            s.peak = s.peak.max(v.abs());
            s.samples.push(v);
        }
    }

    /// Forgets the recording. Whoever waits for its end gets an error.
    pub fn cancel(&self) {
        let mut s = self.lock();
        *s = Taken { rate: s.rate, ended: true, cancelled: true, failed: Some("The recording was cancelled.".into()), ..Taken::default() };
    }

    /// Nothing follows any more.
    pub fn ended(&self) -> bool {
        self.lock().ended
    }

    pub fn seconds(&self) -> f32 {
        let s = self.lock();
        s.samples.len() as f32 / s.rate.max(1) as f32
    }

    /// The recording as a WAV image.
    pub fn wav(&self) -> Result<Vec<u8>, String> {
        let (samples, rate) = {
            let s = self.lock();
            if let Some(e) = &s.failed {
                return Err(e.clone());
            }
            (s.samples.clone(), s.rate)
        };
        encode(&samples, rate)
    }

    /// Up to `count` samples at another rate, counted from the start at that rate. Fewer while they are not recorded yet.
    pub fn at_rate(&self, rate: u32, from: usize, count: usize) -> Result<Vec<f32>, String> {
        let s = self.lock();
        if let Some(e) = &s.failed {
            return Err(e.clone());
        }
        if s.rate == 0 {
            return Ok(Vec::new());
        }
        // The loudness is only known so far, so a live stream is raised less than a whole recording.
        let gain = (0.8 / s.peak.max(0.08)).clamp(1.0, 10.0);
        let step = f64::from(s.rate) / f64::from(rate);
        let mut out = Vec::with_capacity(count);
        for i in from..from + count {
            let start = (i as f64 * step) as usize;
            let end = (((i + 1) as f64 * step) as usize).max(start + 1);
            let Some(part) = s.samples.get(start..end) else { break };
            out.push(part.iter().sum::<f32>() / part.len() as f32 * gain);
        }
        Ok(out)
    }
}

/// A running recording. The stream lives on its own thread, so that opening a device never holds up a frame.
pub struct Recording {
    /// Dropped to end the recording.
    _stop: Sender<()>,
    pub sound: Arc<Sound>,
}

impl Recording {
    pub fn start() -> Result<Self, String> {
        Self::with(microphone)
    }

    /// Plays a WAV file in place of the microphone, for test drivers.
    pub fn play(path: PathBuf) -> Result<Self, String> {
        Self::with(move |sound, stopped| {
            let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let samples = bytes.get(44..).ok_or("no WAV file")?;
            sound.lock().rate = RATE;
            for part in samples.chunks(RATE as usize / 50 * 2) {
                sound.push(part.chunks_exact(2).map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.0));
                if !matches!(stopped.recv_timeout(Duration::from_millis(20)), Err(std::sync::mpsc::RecvTimeoutError::Timeout)) {
                    break;
                }
            }
            Ok(())
        })
    }

    pub(super) fn with(record: impl FnOnce(&Arc<Sound>, &Receiver<()>) -> Result<(), String> + Send + 'static) -> Result<Self, String> {
        let (stop, stopped) = channel::<()>();
        let sound = Arc::new(Sound::default());
        let taken = sound.clone();
        std::thread::Builder::new()
            .name("clanker microphone".into())
            .spawn(move || {
                // The key can be up again before the device is open.
                let done = if gone(&stopped) { Ok(()) } else { record(&taken, &stopped) };
                let mut s = taken.lock();
                if !s.cancelled {
                    s.failed = done.err();
                }
                s.ended = true;
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { _stop: stop, sound })
    }
}

/// The recording was dropped.
fn gone(stopped: &Receiver<()>) -> bool {
    matches!(stopped.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn microphone(_: &Arc<Sound>, _: &Receiver<()>) -> Result<(), String> {
    Err("Voice recording is not available on this system. Type in the chat with ? instead.".into())
}

#[cfg(any(windows, target_os = "macos"))]
fn microphone(sound: &Arc<Sound>, stopped: &Receiver<()>) -> Result<(), String> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    let device = cpal::default_host().default_input_device().ok_or("There is no microphone.")?;
    let config = device.default_input_config().map_err(|e| format!("The microphone cannot be used: {e}"))?;
    let channels = usize::from(config.channels().max(1));
    sound.lock().rate = config.sample_rate();
    let stream_config = config.config();
    macro_rules! open {
        ($sample:ty, $scale:expr) => {{
            let sink = sound.clone();
            device.build_input_stream(
                stream_config,
                move |data: &[$sample], _: &cpal::InputCallbackInfo| {
                    sink.push(data.chunks_exact(channels).map(|f| f.iter().map(|s| $scale(*s)).sum::<f32>() / channels as f32));
                },
                |_| {},
                None,
            )
        }};
    }
    let stream = match config.sample_format() {
        cpal::SampleFormat::F32 => open!(f32, |s: f32| s),
        cpal::SampleFormat::I16 => open!(i16, |s: i16| f32::from(s) / 32768.0),
        cpal::SampleFormat::I32 => open!(i32, |s: i32| s as f32 / 2_147_483_648.0),
        other => return Err(format!("The microphone's sample format {other} is not supported.")),
    }
    .map_err(|e| format!("The microphone cannot be used: {e}"))?;
    if gone(stopped) {
        return Ok(());
    }
    stream.play().map_err(|e| format!("The microphone cannot be used: {e}"))?;
    // The key was released, or the longest time is over.
    let _ = stopped.recv_timeout(LONGEST);
    Ok(())
}

fn encode(samples: &[f32], rate: u32) -> Result<Vec<u8>, String> {
    if samples.len() as f32 / (rate.max(1) as f32) < SHORTEST {
        return Err("Hold the key while you speak.".into());
    }
    let peak = samples.iter().fold(0f32, |p, s| p.max(s.abs()));
    if peak < QUIET {
        return Err("The microphone recorded only silence. Check the default recording device.".into());
    }
    // Quiet microphones are raised, never more than twentyfold.
    let gain = (0.8 / peak).clamp(1.0, 20.0);
    Ok(wav(&resample(samples, rate).iter().map(|s| s * gain).collect::<Vec<_>>()))
}

/// Averages the input over each output sample, which also removes what the lower rate cannot hold.
fn resample(samples: &[f32], rate: u32) -> Vec<f32> {
    if rate <= RATE {
        let length = samples.len() * RATE as usize / rate.max(1) as usize;
        return (0..length)
            .map(|i| {
                let at = i as f64 * f64::from(rate) / f64::from(RATE);
                let (k, part) = (at as usize, at.fract() as f32);
                let a = samples[k.min(samples.len() - 1)];
                a + (samples[(k + 1).min(samples.len() - 1)] - a) * part
            })
            .collect();
    }
    let step = f64::from(rate) / f64::from(RATE);
    (0..(samples.len() as f64 / step) as usize)
        .map(|i| {
            let (from, to) = ((i as f64 * step) as usize, (((i + 1) as f64 * step) as usize).min(samples.len()));
            samples[from..to].iter().sum::<f32>() / (to - from).max(1) as f32
        })
        .collect()
}

pub(super) fn wav(samples: &[f32]) -> Vec<u8> {
    let bytes = samples.len() as u32 * 2;
    let mut out = Vec::with_capacity(44 + bytes as usize);
    out.extend(b"RIFF");
    out.extend((36 + bytes).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(RATE.to_le_bytes());
    out.extend((RATE * 2).to_le_bytes());
    out.extend(2u16.to_le_bytes());
    out.extend(16u16.to_le_bytes());
    out.extend(b"data");
    out.extend(bytes.to_le_bytes());
    out.extend(samples.iter().flat_map(|s| ((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, seconds: f32, loud: f32) -> Vec<f32> {
        (0..(rate as f32 * seconds) as usize).map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin() * loud).collect()
    }

    #[test]
    fn recordings_become_16_khz_mono_wav() {
        for rate in [8_000, 16_000, 44_100, 48_000] {
            let image = encode(&tone(rate, 1.0, 0.1), rate).unwrap();
            assert_eq!(&image[..4], b"RIFF");
            assert_eq!(u32::from_le_bytes(image[24..28].try_into().unwrap()), RATE);
            let samples = (image.len() - 44) / 2;
            assert!(samples.abs_diff(RATE as usize) < 4, "{rate}: {samples}");
            let peak = image[44..].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs()).max().unwrap();
            assert!((24_000..30_000).contains(&peak), "{rate}: {peak}");
        }
    }

    #[test]
    fn a_running_recording_is_read_in_steps_at_a_lower_rate() {
        let sound = Sound::default();
        assert!(sound.at_rate(8_000, 0, 10).unwrap().is_empty());
        sound.lock().rate = 48_000;
        sound.push(tone(48_000, 0.1, 0.4).into_iter());
        assert_eq!(sound.at_rate(8_000, 0, 160).unwrap().len(), 160);
        assert_eq!(sound.at_rate(8_000, 720, 160).unwrap().len(), 80);
        assert!((sound.seconds() - 0.1).abs() < 1e-3);
        let loud = sound.at_rate(8_000, 0, 800).unwrap().into_iter().fold(0f32, |p, v| p.max(v.abs()));
        assert!((0.6..0.9).contains(&loud), "{loud}");
        sound.lock().failed = Some("gone".into());
        assert!(sound.at_rate(8_000, 0, 1).is_err() && sound.wav().is_err());
    }

    #[test]
    fn silence_and_short_taps_are_not_sent() {
        assert!(encode(&tone(48_000, 0.1, 0.5), 48_000).is_err());
        assert!(encode(&vec![0.0; 48_000], 48_000).is_err());
    }
}
