//! video in-engine recording of the presented window image (cargo feature `map-record`).
//!
//! AUTHORED host tool, not game behaviour. Path (no blocking of the frame thread in LIVE mode):
//! swapchain image (after HUD and skill bar) -> GPU copy -> compute pass to NV12 (BT.709 limited
//! range) -> ring of MAP_READ staging buffers (`map_buffer_on_submit`, the map callback fires
//! inside a later `Queue::submit`) -> writer thread -> stdin of an `ffmpeg` child process
//! (Matroska: raw video with capture timestamps, plus sound's mixed PCM as a second track).
//!
//! By default, `auto` selects `hevc_nvenc` when ffmpeg lists it and a 256x144 test encode succeeds
//! with the full argument block. A background thread probes once per viewer start using
//! `-preset p5 -tune hq -rc vbr -cq 26 -b:v 0 -spatial-aq 1 -tag:v hvc1`. Otherwise it falls back to
//! libx264 `-crf 26 -preset veryfast` yuv420p because software HEVC could not sustain 4K60 in testing
//! (see [`fallback_opts`]). The console reports the encoder and reason. Container MP4. Overrides, command line before
//! environment: `--record-codec h264|h265|av1` (D2R_RECORD_CODEC),
//! `--record-encoder auto|sw|nvenc` (D2R_RECORD_ENCODER, explicit `sw` keeps the selected codec), `--record-crf N`
//! (D2R_RECORD_CRF), `--record-preset NAME` (D2R_RECORD_PRESET), `--record-ffmpeg-args "<raw>"`
//! (D2R_RECORD_FFMPEG_ARGS; replaces the encoder argument block). A missing encoder stops the
//! recording with a line; nothing else is chosen silently. ffmpeg: `D2R_FFMPEG`, then
//! `ffmpeg.exe` beside the viewer exe (bundled), then PATH.
//!
//! Modes: LIVE (default): output frame k = floor(t * fps) of the wall clock since the start; a
//! frame that maps to an already written k is skipped, a full ring drops the frame, ffmpeg's
//! constant-rate output repeats the last frame over gaps (counters in the log). OFFLINE
//! (`--record-fps N`): every presented frame is the next output frame, the frame thread waits for
//! a free slot, and the viewer clock advances exactly 1/N s per frame (hooks `dt`/`clock`).
//!
//! Audio (agreed with sound): `audio_source(rate, channels)` declares the mixer,
//! `audio_wanted()` tells it whether a session records (and OFFLINE: pull by the frame step),
//! `push_audio(first_frame, pcm)` hands over each mixed block. AAC 192 kbit/s (AUTHORED),
//! `--record-audio 0` off, `--record-audio-bitrate N[k]`.
//!
//! Each recording resolves settings in order of precedence from the command line, environment,
//! Video page's Recording block (`d2r_options::record::lookup`) and defaults.
//! File, fps (OFFLINE) and pixel format stay as given at start. The five encoders the page offers are
//! probed once on a thread and the table decides each recording's encoder; the recorder writes the
//! page's status board (ffmpeg, probe, next command, live, command-line rows). HOST POLICY.
#![allow(dead_code)]

pub use imp::*;

/// Builds with the recorder show `{K} REC` in the HUD key row unless `D2R_HUD_REC_KEY=0`.
pub fn key_hint() -> Option<&'static str> {
    (cfg!(feature = "map-record") && hint_on(std::env::var("D2R_HUD_REC_KEY").ok().as_deref())).then_some("{K} REC")
}
fn hint_on(env: Option<&str>) -> bool {
    env.map_or(true, |v| v.trim() != "0")
}
/// How long a recorder notice (refused K, encoder stop, file being written) stays on the HUD
/// (AUTHORED).
pub const NOTICE_S: f32 = 6.0;
/// The HUD row of a notice `age_s` old (None after NOTICE_S).
fn notice_row(msg: &str, age_s: f32) -> Option<String> {
    (age_s < NOTICE_S).then(|| format!("REC {msg}"))
}

#[cfg(feature = "map-record")]
#[path = "record/cursor.rs"]
mod cursor;
#[cfg(feature = "map-record")]
#[path = "record/phase.rs"]
mod phase;

#[cfg(feature = "map-record")]
mod imp {
    use serde_json::{Value, json};
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::{Duration, Instant};

    /// Surface usage the capture needs (copy out of the swapchain image).
    pub const SURFACE_USAGE: wgpu::TextureUsages = wgpu::TextureUsages::COPY_SRC;
    /// AUTHORED ring depth (staging buffers in flight; 6 = 0.1 s at 60 fps).
    const RING: usize = 6;

    /// Options from the command line (`arg`); `resolve` adds the environment and the defaults.
    #[derive(Clone, Debug, Default)]
    struct Cli {
        file: Option<PathBuf>,
        fps: Option<u32>,
        codec: Option<String>,
        encoder: Option<String>,
        crf: Option<u32>,
        preset: Option<String>,
        ffmpeg_args: Option<String>,
        format: Option<String>,
        audio: Option<bool>,
        audio_bitrate: Option<u32>,
    }
    static CLI: Mutex<Option<Cli>> = Mutex::new(None);

    /// Recording settings in priority order come from the command line, environment, options page
    /// and defaults. By default, `auto` tries hevc_nvenc (medium = p5, CQ 26) and falls back to
    /// libx264 (veryfast, CRF 26). The MP4 includes AAC audio at 192 kbit/s by default.
    #[derive(Clone, Debug, PartialEq)]
    struct Opts {
        file: Option<PathBuf>,
        fps: u32,
        offline: bool,
        /// h264 | h265 | av1
        codec: String,
        /// auto | sw | nvenc
        encoder: String,
        crf: u32,
        preset: String,
        /// The preset was given (command line, environment or a changed options value). When it
        /// was not, a software encoder (libx264 / libx265, including `auto`'s fallback) uses [`SW_PRESET_UNSET`].
        preset_set: bool,
        /// Replaces the whole encoder argument block when set.
        ffmpeg_args: Option<Vec<String>>,
        format: String,
        audio: bool,
        audio_bitrate: u32,
        /// Where each setting came from (printed at record start).
        from: Vec<String>,
    }
    /// The options page's API (the same crate as `d2r_options`).
    use d2r_ui::options::store::record as page;
    /// The layer below the command line: environment, then the options window
    /// (`record::lookup`, which reads only the environment when no store is installed).
    fn store_layer(flag: &str) -> Option<(String, String)> {
        page::lookup(flag)
    }
    fn opts() -> Opts {
        resolve_layer(&CLI.lock().unwrap().clone().unwrap_or_default(), &store_layer).unwrap_or_else(|e| {
            println!("906 RECORD: {e}; recording settings fall back to the defaults");
            resolve(&Cli::default(), &|_| None).expect("defaults resolve")
        })
    }

    pub const CODECS: &str = "h264|h265|av1";
    fn codec_name(v: &str) -> Option<&'static str> {
        match v.to_ascii_lowercase().as_str() {
            "h264" | "264" | "x264" | "avc" => Some("h264"),
            "h265" | "265" | "x265" | "hevc" => Some("h265"),
            "av1" => Some("av1"),
            _ => None,
        }
    }
    fn encoder_kind(v: &str) -> Option<&'static str> {
        match v.to_ascii_lowercase().as_str() {
            "sw" | "cpu" | "x" => Some("sw"),
            "nvenc" | "gpu" => Some("nvenc"),
            "auto" | "default" => Some("auto"),
            _ => None,
        }
    }
    /// The ffmpeg encoder for (codec, encoder). av1 sw = libsvtav1 (AUTHORED choice).
    fn encoder_name(codec: &str, encoder: &str) -> &'static str {
        match (codec, encoder) {
            ("h264", "nvenc") => "h264_nvenc",
            ("h265", "nvenc") => "hevc_nvenc",
            ("av1", "nvenc") => "av1_nvenc",
            ("h265", _) => "libx265",
            ("av1", _) => "libsvtav1",
            _ => "libx264",
        }
    }
    /// Splits `--record-ffmpeg-args` on whitespace; double quotes group.
    fn split_args(s: &str) -> Vec<String> {
        let (mut out, mut cur, mut q, mut any) = (vec![], String::new(), false, false);
        for c in s.chars() {
            match c {
                '"' => (q, any) = (!q, true),
                c if c.is_whitespace() && !q => {
                    if any {
                        out.push(std::mem::take(&mut cur));
                    }
                    any = false;
                }
                c => (cur, any) = (cur + &c.to_string(), true),
            }
        }
        if any {
            out.push(cur);
        }
        out
    }
    fn bitrate(v: &str) -> Option<u32> {
        let v = v.trim().to_ascii_lowercase();
        match v.strip_suffix('k') {
            Some(n) => n.parse::<u32>().ok().map(|n| n * 1000),
            None => v.parse::<u32>().ok().map(|n| if n < 2000 { n * 1000 } else { n }),
        }
    }

    /// The environment variable of a recorder flag (None: the flag has none).
    const FLAG_ENV: &[(&str, &str)] = &[("--record-codec", "D2R_RECORD_CODEC"), ("--record-encoder", "D2R_RECORD_ENCODER"), ("--record-crf", "D2R_RECORD_CRF"), ("--record-preset", "D2R_RECORD_PRESET"), ("--record-ffmpeg-args", "D2R_RECORD_FFMPEG_ARGS")];
    /// Command line, then `env`, then the defaults (no options store: tests and the old route).
    fn resolve(cli: &Cli, env: &dyn Fn(&str) -> Option<String>) -> Result<Opts, String> {
        resolve_layer(cli, &|flag| FLAG_ENV.iter().find(|(f, _)| *f == flag).and_then(|(_, e)| env(e).filter(|s| !s.trim().is_empty()).map(|v| (v, e.to_string()))))
    }
    /// Command line, then `layer(flag)` = (value in the recorder's syntax, its source),
    /// then the defaults. The layer of a recording is [`store_layer`].
    fn resolve_layer(cli: &Cli, layer: &dyn Fn(&str) -> Option<(String, String)>) -> Result<Opts, String> {
        let mut from = vec![];
        let below = |flag: &str| layer(flag).filter(|(v, _)| !v.trim().is_empty());
        let mut pick = |name: &str, c: Option<String>, flag: &str, d: &str, tag: &str| -> String {
            let (v, src) = match (c, below(flag)) {
                (Some(c), _) => (c, "command line".to_string()),
                (None, Some(l)) => l,
                (None, None) => (d.to_string(), tag.to_string()),
            };
            from.push(format!("{name}={v} ({src})"));
            v
        };
        let codec_v = pick("codec", cli.codec.clone(), "--record-codec", "h265", "default");
        let codec = codec_name(&codec_v).ok_or_else(|| format!("codec {codec_v}: {CODECS}"))?.to_string();
        let enc_v = pick("encoder", cli.encoder.clone(), "--record-encoder", "auto", "default: nvenc when available, else sw");
        let encoder = encoder_kind(&enc_v).ok_or_else(|| format!("encoder {enc_v}: auto|sw|nvenc"))?.to_string();
        let crf_v = pick("crf", cli.crf.map(|c| c.to_string()), "--record-crf", "26", "default");
        let crf: u32 = crf_v.trim().parse().ok().filter(|c| *c <= 63).ok_or_else(|| format!("crf {crf_v}: 0..63"))?;
        let preset_set = cli.preset.is_some() || below("--record-preset").is_some();
        let preset = pick("preset", cli.preset.clone(), "--record-preset", "medium", "default: NVENC p5, libx264/libx265 veryfast");
        let audio = match (cli.audio, below("--record-audio")) {
            (Some(a), _) => a,
            (None, Some((v, src))) => {
                let a = !matches!(v.trim(), "0" | "off" | "false" | "no");
                from.push(format!("audio={} ({src})", if a { "on" } else { "off" }));
                a
            }
            (None, None) => true,
        };
        let audio_bitrate = match (cli.audio_bitrate, below("--record-audio-bitrate")) {
            (Some(r), _) => r,
            (None, Some((v, src))) => {
                let r = bitrate(&v).ok_or_else(|| format!("audio bitrate {v} ({src}): bits per second, e.g. 192k"))?;
                from.push(format!("audio_bitrate={v} ({src})"));
                r
            }
            (None, None) => 192_000,
        };
        let raw = cli.ffmpeg_args.clone().map(|a| (a, "command line".to_string())).or_else(|| below("--record-ffmpeg-args"));
        let ffmpeg_args = match raw {
            Some((a, src)) => {
                let v = split_args(&a);
                if v.is_empty() {
                    return Err("--record-ffmpeg-args: empty".into());
                }
                from.push(format!("ffmpeg_args=\"{a}\" ({src}; replaces the encoder arguments)"));
                Some(v)
            }
            None => None,
        };
        let fps_from_cli = cli.fps;
        let fps = fps_from_cli.unwrap_or(60);
        Ok(Opts {
            file: cli.file.clone(),
            fps,
            offline: fps_from_cli.is_some(),
            codec,
            encoder,
            crf,
            preset,
            preset_set,
            ffmpeg_args,
            format: cli.format.clone().unwrap_or_else(|| "nv12".into()),
            audio,
            audio_bitrate,
            from,
        })
    }

    /// Argument hook: consumes one `--record*` option and its value. Returns how many arguments
    /// were consumed. Options: `--record <file.mp4>`, `--record-fps N` (OFFLINE), `--record-codec
    /// h264|h265|av1`, `--record-encoder auto|sw|nvenc`, `--record-crf N`, `--record-preset NAME`,
    /// `--record-ffmpeg-args "<raw>"` (replaces the encoder argument block), `--record-format
    /// nv12|rgba`, `--record-audio 0|1`, `--record-audio-bitrate N[k]`.
    pub fn arg(flag: &str, value: Option<&str>) -> Result<Option<usize>, String> {
        if !flag.starts_with("--record") {
            return Ok(None);
        }
        let v = value.ok_or_else(|| format!("{flag} needs a value"))?;
        let mut g = CLI.lock().unwrap();
        arg_into(g.get_or_insert_with(Cli::default), flag, v)
    }
    /// The command-line rows for the options page (option id, value as given).
    fn cli_rows(o: &Cli) -> Vec<(String, String)> {
        let mut r = vec![];
        let mut put = |id: &str, v: Option<String>| {
            if let Some(v) = v {
                r.push((id.to_string(), v));
            }
        };
        put(page::ids::ENCODER, o.encoder.clone());
        put(page::ids::CODEC, o.codec.clone());
        put(page::ids::QUALITY, o.crf.map(|c| c.to_string()));
        put(page::ids::PRESET, o.preset.clone());
        put(page::ids::AUDIO, o.audio.map(|a| if a { "1" } else { "0" }.to_string()));
        put(page::ids::AUDIO_BITRATE, o.audio_bitrate.map(|b| format!("{}k", b / 1000)));
        put(page::ids::FFMPEG_ARGS, o.ffmpeg_args.clone());
        r
    }
    fn arg_into(o: &mut Cli, flag: &str, v: &str) -> Result<Option<usize>, String> {
        match flag {
            "--record" => o.file = Some(PathBuf::from(v)),
            "--record-fps" => {
                let f: u32 = v.parse().map_err(|_| format!("--record-fps {v}: frames per second"))?;
                if !(1..=240).contains(&f) {
                    return Err(format!("--record-fps {v}: 1..240"));
                }
                o.fps = Some(f);
            }
            "--record-codec" => o.codec = Some(codec_name(v).ok_or_else(|| format!("--record-codec {v}: {CODECS}"))?.into()),
            "--record-encoder" => o.encoder = Some(encoder_kind(v).ok_or_else(|| format!("--record-encoder {v}: auto|sw|nvenc"))?.into()),
            "--record-crf" | "--record-quality" => o.crf = Some(v.parse().ok().filter(|c| *c <= 63).ok_or_else(|| format!("{flag} {v}: 0..63"))?),
            "--record-preset" => o.preset = Some(v.into()),
            "--record-ffmpeg-args" => o.ffmpeg_args = Some(v.into()),
            "--record-format" => {
                if v != "nv12" && v != "rgba" {
                    return Err(format!("--record-format {v}: nv12|rgba"));
                }
                o.format = Some(v.into());
            }
            "--record-audio" => o.audio = Some(!matches!(v, "0" | "off" | "false" | "no")),
            "--record-audio-bitrate" => o.audio_bitrate = Some(bitrate(v).ok_or_else(|| format!("{flag} {v}: bits per second, e.g. 192k"))?),
            _ => return Err(format!("{flag}: unknown (--record, --record-fps, --record-codec, --record-encoder, --record-crf, --record-preset, --record-ffmpeg-args, --record-format, --record-audio, --record-audio-bitrate)")),
        }
        Ok(Some(2))
    }

    /// Without a `D2R_FFMPEG` override, search beside the executable, then on `PATH`,
    /// then in Windows installation and package folders.
    #[derive(Clone, Debug, Default)]
    struct Places {
        /// `D2R_FFMPEG`: when set, the only place (no fallback: the user named one)
        env: Option<PathBuf>,
        /// the viewer exe's folder (`bin/` of a package)
        exe_dir: Option<PathBuf>,
        path: Option<std::ffi::OsString>,
        local_appdata: Option<PathBuf>,
        /// `%SCOOP%`, else `%USERPROFILE%\scoop`
        scoop: Option<PathBuf>,
        /// `%ChocolateyInstall%`, else `C:\ProgramData\chocolatey`
        choco: Option<PathBuf>,
        /// `%ProgramFiles%`, `%ProgramFiles(x86)%`, `C:\` (for `C:\ffmpeg\bin`)
        roots: Vec<PathBuf>,
    }
    impl Places {
        fn from_env() -> Self {
            let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
            let mut roots: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)"].iter().filter_map(|k| var(k)).collect();
            roots.push(PathBuf::from("C:\\"));
            Places {
                env: var("D2R_FFMPEG"),
                exe_dir: std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)),
                path: std::env::var_os("PATH"),
                local_appdata: var("LOCALAPPDATA"),
                scoop: var("SCOOP").or_else(|| var("USERPROFILE").map(|u| u.join("scoop"))),
                choco: var("ChocolateyInstall").or_else(|| Some(PathBuf::from("C:\\ProgramData\\chocolatey"))),
                roots,
            }
        }
    }
    /// `dir\ffmpeg.exe`, then `dir\<ffmpeg*>\bin\ffmpeg.exe`, `dir\<ffmpeg*>\ffmpeg.exe` and
    /// `dir\<ffmpeg*>\<any>\bin\ffmpeg.exe` (an unpacked build or a WinGet package), names sorted.
    fn ffmpeg_in_dir(dir: &Path, also_unpacked: bool) -> Vec<PathBuf> {
        let mut out = vec![dir.join("ffmpeg.exe")];
        if !also_unpacked {
            return out;
        }
        let subdirs = |d: &Path| -> Vec<PathBuf> {
            let mut v: Vec<PathBuf> = std::fs::read_dir(d).map(|r| r.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_dir()).collect()).unwrap_or_default();
            v.sort();
            v
        };
        for s in subdirs(dir).into_iter().filter(|s| s.file_name().is_some_and(|n| n.to_string_lossy().to_ascii_lowercase().contains("ffmpeg"))) {
            out.push(s.join("bin").join("ffmpeg.exe"));
            out.push(s.join("ffmpeg.exe"));
            out.extend(subdirs(&s).into_iter().map(|t| t.join("bin").join("ffmpeg.exe")));
        }
        out
    }
    /// The search order, first hit wins (AUTHORED HOST POLICY). (label, candidate files).
    fn ffmpeg_candidates(pl: &Places) -> Vec<(String, Vec<PathBuf>)> {
        let mut c: Vec<(String, Vec<PathBuf>)> = vec![];
        if let Some(e) = &pl.env {
            c.push(("D2R_FFMPEG".into(), vec![e.clone()]));
            return c;
        }
        if let Some(x) = &pl.exe_dir {
            c.push(("beside the viewer".into(), vec![x.join("ffmpeg.exe")]));
        }
        if let Some(p) = &pl.path {
            c.push(("PATH".into(), std::env::split_paths(p).map(|d| d.join("ffmpeg.exe")).collect()));
        }
        if let Some(l) = &pl.local_appdata {
            let wg = l.join("Microsoft").join("WinGet");
            c.push(("WinGet links".into(), vec![wg.join("Links").join("ffmpeg.exe")]));
            c.push(("WinGet packages".into(), ffmpeg_in_dir(&wg.join("Packages"), true).into_iter().skip(1).collect()));
        }
        if let Some(s) = &pl.scoop {
            c.push(("scoop shims".into(), vec![s.join("shims").join("ffmpeg.exe")]));
        }
        if let Some(ch) = &pl.choco {
            c.push(("chocolatey bin".into(), vec![ch.join("bin").join("ffmpeg.exe")]));
        }
        for r in &pl.roots {
            c.push((format!("{}", r.join("ffmpeg").join("bin").display()), vec![r.join("ffmpeg").join("bin").join("ffmpeg.exe")]));
        }
        if let Some(pkg) = pl.exe_dir.as_ref().and_then(|x| x.parent()) {
            c.push(("the package folder".into(), ffmpeg_in_dir(pkg, true)));
            if let Some(up) = pkg.parent() {
                c.push(("the package folder's parent".into(), ffmpeg_in_dir(up, true)));
            }
        }
        c
    }
    /// (the first existing candidate and its place, every place searched for the K block).
    fn search_ffmpeg(pl: &Places) -> (Option<(PathBuf, String)>, Vec<String>) {
        let mut searched = vec![];
        for (label, files) in ffmpeg_candidates(pl) {
            if let Some(f) = files.iter().find(|f| f.is_file()) {
                return (Some((f.clone(), label)), searched);
            }
            searched.push(match (label.as_str(), files.len()) {
                ("PATH", n) => format!("PATH ({n} folders)"),
                (_, 1) => format!("{label}: {}", files[0].display()),
                (_, 0) => format!("{label}: none"),
                (_, n) => format!("{label}: {} ({n} candidates)", files[0].parent().map_or(String::new(), |d| d.display().to_string())),
            });
        }
        if pl.env.is_none() {
            searched.insert(0, "D2R_FFMPEG: not set".into());
        }
        (None, searched)
    }
    /// The one console block when no ffmpeg is found.
    fn ffmpeg_missing_block(searched: &[String], exe_dir: Option<&Path>) -> String {
        let mut s = String::from("906 RECORD: recording unavailable: ffmpeg.exe was not found (the shared zip does not include it).\n  Searched, in order:");
        for p in searched {
            s += &format!("\n    {p}");
        }
        s += &format!("\n  To record: run `winget install ffmpeg` and restart the viewer, or copy ffmpeg.exe into {}, or set D2R_FFMPEG to its full path.", exe_dir.map_or("the viewer's folder".into(), |d| d.display().to_string()));
        s
    }
    /// `D2R_FFMPEG`, else `ffmpeg.exe` beside the viewer exe, else PATH, else the Windows install places
    /// .
    fn find_ffmpeg() -> Option<PathBuf> {
        search_ffmpeg(&Places::from_env()).0.map(|(p, _)| p)
    }
    fn find_ffmpeg_in(env: Option<PathBuf>, exe_dir: Option<PathBuf>, path: Option<std::ffi::OsString>) -> Option<PathBuf> {
        search_ffmpeg(&Places { env, exe_dir, path, ..Default::default() }).0.map(|(p, _)| p)
    }

    /// NVENC preset for an x264-style preset name (AUTHORED mapping); p1..p7 pass through.
    fn nvenc_preset(p: &str) -> Result<&'static str, String> {
        Ok(match p.to_ascii_lowercase().as_str() {
            "p1" | "ultrafast" | "superfast" => "p1",
            "p2" | "veryfast" => "p2",
            "p3" | "faster" => "p3",
            "p4" | "fast" => "p4",
            "p5" | "medium" => "p5",
            "p6" | "slow" => "p6",
            "p7" | "slower" | "veryslow" | "placebo" => "p7",
            _ => return Err(format!("preset {p}: an x264 preset name or p1..p7 for nvenc")),
        })
    }

    /// The encoder argument block (after `-i`, before the colour tags and the output).
    /// Software encoders use `-preset P -crf N -pix_fmt yuv420p`. For libsvtav1, P is a number 0..13.
    /// NVENC uses the same quality number in `-preset p1..p7 -tune hq -rc vbr -cq N -b:v 0 -spatial-aq 1`.
    /// The input stays NV12 (no pixel-format conversion). `auto` gives the nvenc block here; the
    /// recorder falls back to [`fallback_opts`] when the probe refuses it.
    fn encoder_args(o: &Opts) -> Result<(String, Vec<String>), String> {
        if let Some(raw) = &o.ffmpeg_args {
            let name = raw.iter().position(|a| a == "-c:v" || a == "-vcodec" || a == "-codec:v").and_then(|i| raw.get(i + 1)).cloned().unwrap_or_else(|| "custom".into());
            return Ok((name, raw.clone()));
        }
        let name = encoder_name(&o.codec, if o.encoder == "auto" { "nvenc" } else { &o.encoder });
        let crf = o.crf.to_string();
        let mut a: Vec<String> = vec!["-c:v".into(), name.into()];
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        match name {
            "libx264" | "libx265" => a.extend(s(&["-preset", if o.preset_set { &o.preset } else { SW_PRESET_UNSET }, "-crf", &crf, "-pix_fmt", "yuv420p"])),
            "libsvtav1" => {
                let p: u32 = o.preset.parse().map_err(|_| format!("preset {}: libsvtav1 takes a number 0..13", o.preset))?;
                a.extend(s(&["-preset", &p.to_string(), "-crf", &crf, "-pix_fmt", "yuv420p"]));
            }
            _ => a.extend(s(&["-preset", nvenc_preset(&o.preset)?, "-tune", "hq", "-rc", "vbr", "-cq", &crf, "-b:v", "0", "-spatial-aq", "1"])),
        }
        if name == "libx265" || name == "hevc_nvenc" {
            a.extend(s(&["-tag:v", "hvc1"]));
        }
        Ok((name.to_string(), a))
    }
    /// libx264 and libx265 use veryfast at every resolution unless a preset is explicit.
    /// This also applies to the automatic software fallback. NVENC defaults to medium (p5).
    const SW_PRESET_UNSET: &str = "veryfast";
    /// If NVENC fails to open in `auto`, use software H.264 (libx264 veryfast CRF 26 by default).
    /// Software HEVC could not sustain 4K60 in testing and remains available through `sw`.
    fn fallback_opts(o: &Opts) -> Opts {
        let codec = if o.codec == "h265" { "h264".to_string() } else { o.codec.clone() };
        Opts { encoder: "sw".into(), codec, ..o.clone() }
    }
    /// hevc26: the console's reason for a fallback that changes the codec.
    fn fallback_note(o: &Opts) -> &'static str {
        if o.codec == "h265" { "; H.264, because software HEVC does not keep 4K60 frames" } else { "" }
    }
    /// Does `ffmpeg -encoders` output list `encoder` (the name is the second column)?
    fn encoders_list_has(text: &str, encoder: &str) -> bool {
        text.lines().any(|l| l.split_whitespace().nth(1) == Some(encoder))
    }
    /// `auto`'s probe: listed by this ffmpeg AND a two-frame 256x144 NV12 test encode with the full
    /// argument block opens and finishes. Err = why not (for the console line).
    fn probe_auto(ff: &Path, name: &str, args: &[String]) -> Result<(), String> {
        let q = |c: &mut std::process::Command| c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).output();
        let list = q(no_window(&mut std::process::Command::new(ff)).args(["-hide_banner", "-encoders"])).map_err(|e| format!("ffmpeg -encoders did not run: {e}"))?;
        if !encoders_list_has(&String::from_utf8_lossy(&list.stdout), name) {
            return Err(format!("{name} is not in this ffmpeg's encoder list"));
        }
        let t = q(no_window(&mut std::process::Command::new(ff)).args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "color=black:s=256x144:r=30,format=nv12", "-frames:v", "2"]).args(args).args(["-f", "null", "-"]))
            .map_err(|e| format!("the test encode did not run: {e}"))?;
        if t.status.success() {
            return Ok(());
        }
        let err = String::from_utf8_lossy(&t.stderr);
        let last = err.lines().map(str::trim).filter(|l| !l.is_empty()).last().unwrap_or("no message");
        Err(format!("{name} is listed, but a 256x144 test encode failed ({last})"))
    }

    /// ffmpeg never opens a console window of its own (CREATE_NO_WINDOW).
    #[cfg(windows)]
    fn no_window(c: &mut std::process::Command) -> &mut std::process::Command {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000)
    }

    /// Other platforms have no console window to suppress: the command is returned as it is.
    #[cfg(not(windows))]
    fn no_window(c: &mut std::process::Command) -> &mut std::process::Command {
        c
    }

    /// Does this ffmpeg have a working `encoder`? Encodes two tiny frames (run once, on a thread).
    fn probe(ff: &Path, encoder: &str) -> bool {
        no_window(&mut std::process::Command::new(ff))
            .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "color=black:s=256x144:r=30", "-frames:v", "2", "-c:v", encoder, "-f", "null", "-"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    /// The probe table of the options page: each of `page::PROBE_ENCODERS` with the
    /// recorder's default block for it (`probe_auto`: listed by this ffmpeg and a 256x144 test encode).
    fn probe_table(ff: &Path) -> Vec<(String, Result<(), String>)> {
        page::PROBE_ENCODERS.iter().map(|&name| {
            let (codec, encoder) = match name {
                "h264_nvenc" => ("h264", "nvenc"),
                "hevc_nvenc" => ("h265", "nvenc"),
                "av1_nvenc" => ("av1", "nvenc"),
                "libx265" => ("h265", "sw"),
                _ => ("h264", "sw"),
            };
            let mut o = resolve(&Cli::default(), &|_| None).expect("defaults resolve");
            (o.codec, o.encoder) = (codec.into(), encoder.into());
            let r = encoder_args(&o).and_then(|(n, a)| probe_auto(ff, &n, &a));
            (name.to_string(), r)
        }).collect()
    }
    /// The encoder for `o` from a finished probe table: Ok(Some) = record with it,
    /// Ok(None) = the table does not list it (probe it as before), Err = why K refuses.
    fn pick_from_table(o: &Opts, table: &[(String, Result<(), String>)]) -> Result<Option<(String, Vec<String>)>, String> {
        let (name, args) = encoder_args(o)?;
        if o.ffmpeg_args.is_some() {
            return Ok(Some((name, args))); // raw arguments: ffmpeg itself reports a missing encoder
        }
        let opens = |n: &str| table.iter().find(|(t, _)| t == n).map(|(_, r)| r.clone());
        match (opens(&name), o.encoder.as_str()) {
            (Some(Ok(())), _) => Ok(Some((name, args))),
            (Some(Err(why)), "auto") => {
                let (f, fa) = encoder_args(&fallback_opts(o))?;
                match opens(&f) {
                    Some(Ok(())) => Ok(Some((f, fa))),
                    Some(Err(w2)) => Err(format!("auto: {why}; fallback {w2}")),
                    None => Ok(None),
                }
            }
            (Some(Err(why)), _) => Err(why),
            (None, _) => Ok(None),
        }
    }
    /// The page's "next recording" text for `o`.
    fn next_text(o: &Opts, ff: bool, table: Option<&[(String, Result<(), String>)]>) -> Result<String, String> {
        if !ff {
            return Err("ffmpeg.exe not found: winget install ffmpeg (then restart), or copy ffmpeg.exe into the viewer's bin folder".into());
        }
        let (name, args) = match table.map(|t| pick_from_table(o, t)) {
            Some(Ok(Some(p))) => p,
            Some(Err(e)) => return Err(e),
            _ => {
                let (n, a) = encoder_args(o)?;
                (if o.encoder == "auto" && o.ffmpeg_args.is_none() { format!("{n} (auto, probing)") } else { n }, a)
            }
        };
        Ok(format!("{name}: {}", args.join(" ")))
    }

    /// One printable command line (arguments with spaces quoted).
    fn show(cmd: &std::process::Command) -> String {
        std::iter::once(cmd.get_program()).chain(cmd.get_args()).map(|a| {
            let a = a.to_string_lossy();
            if a.contains(' ') { format!("\"{a}\"") } else { a.into_owned() }
        }).collect::<Vec<_>>().join(" ")
    }

    struct Slot {
        buf: wgpu::Buffer,
    }
    /// A mapped slot handed to the writer: output frame index and the session it belongs to.
    struct Job {
        slot: usize,
        k: u64,
        ok: bool,
        /// The session's video time 0 (frame k is at origin + k / fps).
        origin: Instant,
    }

    /// Mixed PCM from sound's mixer: interleaved f32, `first` = the mixer's sample-clock index
    /// of the first frame, `at` = when it was pushed (LIVE alignment).
    struct AudioBlock {
        first: u64,
        pcm: Vec<f32>,
        at: Instant,
    }
    /// AUTHORED queue depth (blocks; one block per viewer frame or device tap block).
    const AUDIO_QUEUE: usize = 512;
    static AUDIO_SRC: Mutex<Option<(u32, u16)>> = Mutex::new(None);
    /// 0 = no session records audio, 1 = LIVE, 2 = OFFLINE.
    static AUDIO_WANTED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
    static AUDIO_TX: Mutex<Option<std::sync::mpsc::SyncSender<AudioBlock>>> = Mutex::new(None);
    static AUDIO_DROPS: AtomicU64 = AtomicU64::new(0);

    /// sound: declares the mixer (once, when it is created). Interleaved f32 at `rate`, `channels`.
    pub fn audio_source(rate: u32, channels: u16) {
        if rate > 0 && channels > 0 {
            *AUDIO_SRC.lock().unwrap() = Some((rate, channels));
        }
    }
    /// sound: None = no recording wants audio; Some(offline). OFFLINE: the mixer is pulled by
    /// the frame step (dt = 1/fps), never by the wall clock.
    pub fn audio_wanted() -> Option<bool> {
        match AUDIO_WANTED.load(Relaxed) {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        }
    }
    /// sound: one block of the mix. Never blocks; a full queue drops the block (counted; the
    /// writer fills the gap in the sample clock with silence).
    pub fn push_audio(first_frame: u64, pcm: &[f32]) {
        if AUDIO_WANTED.load(Relaxed) == 0 || pcm.is_empty() {
            return;
        }
        let at = Instant::now();
        if let Some(tx) = AUDIO_TX.lock().unwrap().as_ref() {
            if tx.try_send(AudioBlock { first: first_frame, pcm: pcm.to_vec(), at }).is_err() {
                AUDIO_DROPS.fetch_add(1, Relaxed);
            }
        }
    }
    #[derive(Default)]
    struct Counters {
        captured: AtomicU64,
        written: AtomicU64,
        repeated: AtomicU64,
        write_us: AtomicU64,
        failed: AtomicBool,
    }
    struct Session {
        file: PathBuf,
        tx: Sender<Job>,
        writer: Option<std::thread::JoinHandle<Value>>,
        started: Option<Instant>,
        start_ms: f64,
        last_k: Option<u64>,
        dropped: u64,
        skipped: u64,
        waited_ms: f64,
        /// Frames skipped while the warm thread builds the capture resources.
        warm_skipped: u64,
        cnt: Arc<Counters>,
    }

    /// recwarm off switch: `D2R_RECORD_WARM_THREAD=0` (also off/false/no).
    fn warm_thread_on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| warm_switch(std::env::var("D2R_RECORD_WARM_THREAD").ok().as_deref()))
    }
    fn warm_switch(v: Option<&str>) -> bool {
        !matches!(v.map(|s| s.trim().to_ascii_lowercase()).as_deref(), Some("0" | "off" | "false" | "no"))
    }
    fn make_slots(device: &wgpu::Device, fb: u64) -> Vec<Slot> {
        (0..RING).map(|i| Slot { buf: device.create_buffer(&wgpu::BufferDescriptor { label: Some(&format!("record staging {i}")), size: fb, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false }) }).collect()
    }

    struct Gpu {
        tex: wgpu::Texture,
        nv12: wgpu::Buffer,
        bind: wgpu::BindGroup,
        pipe: wgpu::ComputePipeline,
    }

    pub struct PreparedExtent {
        output: [u32; 2],
        size: [u32; 2],
        row: u32,
        frame_bytes: u64,
        nv12: bool,
    }

    impl PreparedExtent {
        fn new(output: [u32; 2], size: [u32; 2], prefer_nv12: bool) -> Option<Self> {
            let [w, h] = size;
            let nv12 = prefer_nv12 && w % 4 == 0 && h % 2 == 0;
            let alignment = u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
            let row = if nv12 {
                w
            } else {
                (u64::from(w) * 4).div_ceil(alignment).checked_mul(alignment)?.try_into().ok()?
            };
            let frame_bytes = if nv12 {
                (u64::from(w) * u64::from(h)).checked_mul(3)? / 2
            } else {
                u64::from(row) * u64::from(h)
            };
            Some(Self { output, size, row, frame_bytes, nv12 })
        }

        fn for_resize(output: [u32; 2], prefer_nv12: bool, limits: &wgpu::Limits) -> Result<Self, String> {
            if output.into_iter().any(|n| n < 2 || n > limits.max_texture_dimension_2d) {
                return Err(format!("recording cannot use output extent {output:?}"));
            }
            // WM1's exact 16:9 multiple can have an odd height. The default
            // encoders use 4:2:0, so capture an even rectangle from the top left.
            let size = output.map(|n| n & !1);
            let layout = Self::new(output, size, prefer_nv12)
                .ok_or_else(|| format!("recording buffer size overflow at {size:?}"))?;
            if layout.frame_bytes > limits.max_buffer_size
                || (layout.nv12 && (layout.frame_bytes > u64::from(limits.max_storage_buffer_binding_size)
                    || (size[0] / 4).div_ceil(8) > limits.max_compute_workgroups_per_dimension
                    || (size[1] / 2).div_ceil(8) > limits.max_compute_workgroups_per_dimension))
            {
                return Err(format!("recording capture at {size:?} exceeds device limits"));
            }
            Ok(layout)
        }
    }

    pub struct Recorder {
        o: Opts,
        ff: Option<PathBuf>,
        /// Set once the probe is done: Some((encoder name, argument block)) = the encoder sessions
        /// use (for `auto`: nvenc or the x264 fallback); None: no working encoder (recording stops).
        codec: Arc<OnceLock<Option<(String, Vec<String>)>>>,
        /// The requested (encoder name, encoder argument block), or why the settings are invalid.
        enc: Result<(String, Vec<String>), String>,
        output_size: [u32; 2],
        size: [u32; 2],
        row: u32,
        frame_bytes: u64,
        /// Created on the first captured frame (no memory while nothing is recorded).
        slots: Arc<OnceLock<Vec<Slot>>>,
        free: Vec<usize>,
        free_tx: Sender<usize>,
        free_rx: Receiver<usize>,
        /// The NV12 pass, built with the slots on the "906 record warm" thread at the
        /// first K (pipeline compile and allocations never on the frame thread).
        gpu: Arc<OnceLock<Option<Gpu>>>,
        /// A clone of the render device for the warm thread.
        device: wgpu::Device,
        /// The warm thread was started for this capture extent.
        warming: bool,
        prefer_nv12: bool,
        nv12: bool,
        cursor: super::cursor::Capture,
        out: PathBuf,
        session: Option<Session>,
        count: u32,
        reports: Vec<Value>,
        capture_ms: Vec<f64>,
        offline_frames: u64,
        t0: Instant,
        /// The latest recorder notice for the HUD.
        notice: Option<(String, Instant)>,
        /// The places searched when no ffmpeg was found (for the K block).
        ff_searched: Vec<String>,
        /// The five-encoder probe table (filled once on the "906 record probe5" thread).
        table: Arc<OnceLock<Vec<(String, Result<(), String>)>>>,
        /// Options store generation and probe state the board's `next` was computed for.
        board_seen: Option<(u64, bool)>,
        /// An Rgba16Float (HDR) swap image -> RGBA8 before the capture copy; SDR: the swap itself, no GPU objects.
        capture_rgba8: d2r_render::display_capture::ToRgba8,
        /// LIVE + SMAA T2x records the mean of the two newest presented frames (super::phase).
        mean: super::phase::Mean,
    }

    /// The encoder decision for `o` (a new lock): from the probe table when it is done,
    /// else the probe threads as before (auto: nvenc test encode, then the x264 fallback).
    fn pick_encoder(ff: &Option<PathBuf>, o: &Opts, enc: &Result<(String, Vec<String>), String>, table: Option<&Vec<(String, Result<(), String>)>>) -> Arc<OnceLock<Option<(String, Vec<String>)>>> {
        let codec: Arc<OnceLock<Option<(String, Vec<String>)>>> = Arc::new(OnceLock::new());
        if let (Some(_), Ok(_), Some(t)) = (ff, enc, table) {
            match pick_from_table(o, t) {
                Ok(Some((name, args))) => {
                    // hevc26: a fallback taken from the table says which encoder did not open and why the codec changed.
                    let primary = enc.as_ref().map_or(String::new(), |e| e.0.clone());
                    let why = if o.encoder == "auto" && o.ffmpeg_args.is_none() && name != primary { format!("; auto fallback: {primary} does not open{}", fallback_note(o)) } else { String::new() };
                    println!("906 RECORD encoder: {name} (recopts: from the probe table{why}) {}", args.get(2..).map_or(String::new(), |a| a.join(" ")));
                    let _ = codec.set(Some((name, args)));
                    return codec;
                }
                Err(why) => {
                    println!("906 RECORD encoder: none ({why}; recopts probe table); K records nothing");
                    let _ = codec.set(None);
                    return codec;
                }
                Ok(None) => {}
            }
        }
        match (ff, enc) {
            (Some(_), Ok(e)) if o.ffmpeg_args.is_some() => {
                let _ = codec.set(Some(e.clone())); // raw arguments: ffmpeg itself reports a missing encoder
            }
            (Some(p), Ok((name, args))) if o.encoder == "auto" => {
                // Probe NVENC first and report the reason for any software fallback.
                let (c, p, name, args, fb, note) = (codec.clone(), p.clone(), name.clone(), args.clone(), encoder_args(&fallback_opts(o)), fallback_note(o));
                let _ = std::thread::Builder::new().name("906 record probe".into()).spawn(move || {
                    let pick = match (probe_auto(&p, &name, &args), fb) {
                        (Ok(()), _) => {
                            println!("906 RECORD encoder: {name} (auto: listed by this ffmpeg and a 256x144 test encode succeeded; AUTHORED settings {})", args[2..].join(" "));
                            Some((name, args))
                        }
                        (Err(why), Ok((f, fa))) => {
                            let ok = probe(&p, &f);
                            println!("906 RECORD encoder: {f} {} (auto fallback: {why}{note}){}", fa[2..].join(" "), if ok { "" } else { "; the fallback is not in this ffmpeg either: K records nothing" });
                            ok.then_some((f, fa))
                        }
                        (Err(why), Err(e)) => {
                            println!("906 RECORD encoder: none (auto: {why}; fallback settings invalid: {e}); K records nothing");
                            None
                        }
                    };
                    let _ = c.set(pick);
                });
            }
            (Some(p), Ok((name, args))) => {
                let (c, p, name, args) = (codec.clone(), p.clone(), name.clone(), args.clone());
                let _ = std::thread::Builder::new().name("906 record probe".into()).spawn(move || {
                    let ok = probe(&p, &name);
                    let _ = c.set(ok.then_some((name, args)));
                });
            }
            (Some(_), Err(e)) => {
                let _ = codec.set(None);
                println!("906 RECORD: {e}; recording off, the viewer keeps running");
            }
            (None, _) => {
                let _ = codec.set(None);
                // The missing-ffmpeg block is printed by `new` (with --record) or at K.
            }
        }
        codec
    }

    impl Recorder {
        /// `size`: the swapchain image (window client) size. Starts the encoder probe on a thread.
        pub fn new(device: &wgpu::Device, size: [u32; 2], out: &Path, t0: Instant) -> Self {
            let o = opts();
            let (hit, ff_searched) = search_ffmpeg(&Places::from_env());
            let ff_label = hit.as_ref().map(|(p, place)| format!("{} ({place})", p.display()));
            match &ff_label {
                Some(l) => println!("906 RECORD ffmpeg: {l} (ffpath: D2R_FFMPEG, beside the viewer, PATH, WinGet, scoop, chocolatey, Program Files, the package folder and its parent; first hit wins)"),
                None if o.file.is_some() => println!("{}", ffmpeg_missing_block(&ff_searched, std::env::current_exe().ok().as_deref().and_then(Path::parent))),
                None => println!("906 RECORD: no ffmpeg.exe found; K explains where it was looked for (ffpath)"),
            }
            let ff = hit.map(|(p, _)| p);
            let enc = encoder_args(&o);
            let codec = pick_encoder(&ff, &o, &enc, None);
            // The options page's probe table (five encoders, once, off the frame thread).
            let table: Arc<OnceLock<Vec<(String, Result<(), String>)>>> = Arc::new(OnceLock::new());
            let cli = CLI.lock().unwrap().clone().unwrap_or_default();
            page::update(|s| {
                s.wired = true;
                s.ffmpeg = ff_label.clone();
                s.probe = if ff.is_some() { page::Probe::Running } else { page::Probe::Unknown };
                s.cli = cli_rows(&cli);
                s.live = false;
                s.next = Some(next_text(&o, ff.is_some(), None));
            });
            if let Some(p) = ff.clone() {
                let t = table.clone();
                let _ = std::thread::Builder::new().name("906 record probe5".into()).spawn(move || {
                    let tab = probe_table(&p);
                    println!("906 RECORD probe (recopts, options page): {}", tab.iter().map(|(n, r)| format!("{n} {}", if r.is_ok() { "ok" } else { "no" })).collect::<Vec<_>>().join(", "));
                    page::update(|s| s.probe = page::Probe::Done(tab.clone()));
                    let _ = t.set(tab);
                });
            }
            let prefer_nv12 = o.format == "nv12";
            let PreparedExtent { row, frame_bytes, nv12, .. } =
                PreparedExtent::new(size, size, prefer_nv12).expect("startup recording layout");
            let (free_tx, free_rx) = channel();
            let mut o = o;
            if !nv12 {
                o.format = "rgba".into();
            }
            Self { o, ff, codec, enc, output_size: size, size, row, frame_bytes, slots: Arc::new(OnceLock::new()), free: (0..RING).collect(), free_tx, free_rx, gpu: Arc::new(OnceLock::new()), device: device.clone(), warming: false, prefer_nv12, nv12, cursor: Default::default(), out: out.to_path_buf(), session: None, count: 0, reports: vec![], capture_ms: vec![], offline_frames: 0, t0, notice: None, table, board_seen: None, ff_searched, capture_rgba8: Default::default(), mean: Default::default() }
        }
        /// Builds the staging ring and the NV12 pass (shader compile, pipeline, texture,
        /// buffers) on the "906 record warm" thread, once. The first capture used to build them on the
        /// frame thread: 101 ms in rec_k hold k3 and 14.2 s in dlsskeys hold4 (K pressed while
        /// the scene was still binding). Frames before they are ready are skipped and counted.
        /// `D2R_RECORD_WARM_THREAD=0`: the old way (built inside the first capture).
        fn warm(&mut self) {
            if self.warming || !warm_thread_on() {
                return;
            }
            self.warming = true;
            let (device, slots, gpu, fb, size, nv12) = (self.device.clone(), self.slots.clone(), self.gpu.clone(), self.frame_bytes, self.size, self.nv12);
            let spawned = std::thread::Builder::new().name("906 record warm".into()).spawn(move || {
                let t = Instant::now();
                slots.get_or_init(|| make_slots(&device, fb));
                gpu.get_or_init(|| nv12.then(|| Gpu::new(&device, size)));
                println!("906 RECORD capture resources ready in {:.1} ms on the warm thread (staging ring {RING} x {:.1} MB{}; recwarm, D2R_RECORD_WARM_THREAD=0 = built inside the first capture)", t.elapsed().as_secs_f64() * 1000., fb as f64 / 1e6, if nv12 { ", NV12 pass" } else { "" });
            });
            if spawned.is_err() {
                self.warming = false; // no thread: the first capture builds them as before
            }
        }
        /// Starts recording at once when `--record` was given (call once before the first frame).
        pub fn start_if_asked(&mut self) {
            if self.o.file.is_some() {
                self.toggle();
            }
        }
        pub fn recording(&self) -> bool {
            self.session.is_some()
        }
        /// Validate the new capture layout while the old window state is still live.
        /// The next recording warms the GPU resources lazily as on startup.
        pub fn prepare_idle_extent(&self, output: [u32; 2]) -> Result<PreparedExtent, String> {
            if self.recording() {
                return Err("recording is active".into());
            }
            PreparedExtent::for_resize(output, self.prefer_nv12, &self.device.limits())
        }
        /// Publish after surface, renderer and window generation checks succeed.
        /// The caller keeps recording idle between prepare and install.
        pub fn install_idle_extent(&mut self, prepared: PreparedExtent) {
            assert!(!self.recording(), "defer WM1 resize while recording");
            if self.output_size == prepared.output {
                return;
            }
            self.output_size = prepared.output;
            self.size = prepared.size;
            self.row = prepared.row;
            self.frame_bytes = prepared.frame_bytes;
            self.nv12 = prepared.nv12;
            self.o.format = if self.nv12 { "nv12" } else { "rgba" }.into();

            // Writers hold their own slot Arc and a sender for the old free list.
            // Late map callbacks still feed those writers, independently of this ring.
            self.slots = Arc::new(OnceLock::new());
            self.gpu = Arc::new(OnceLock::new());
            self.warming = false;
            self.free = (0..RING).collect();
            (self.free_tx, self.free_rx) = channel();
            if self.size != self.output_size {
                println!("906 RECORD: capture uses {:?} of {:?} for even video dimensions", self.size, self.output_size);
            }
        }
        /// OFFLINE: the fixed step of the viewer clock while a session runs.
        pub fn dt(&self) -> Option<f64> {
            (self.o.offline && self.session.is_some()).then(|| 1. / self.o.fps as f64)
        }
        /// OFFLINE: the viewer clock (frames written / fps) while a session runs.
        pub fn clock(&self, real: f32) -> f32 {
            if self.o.offline && self.session.is_some() { self.offline_frames as f32 / self.o.fps as f32 } else { real }
        }
        /// A short HUD notice for NOTICE_S seconds (the console line stays as it is).
        fn note(&mut self, msg: String) {
            self.notice = Some((msg, Instant::now()));
        }
        /// K (nofkeys; F9 alias): starts a new session (a new file) or ends the running one.
        pub fn toggle(&mut self) {
            if self.session.is_some() {
                self.end();
                return;
            }
            // The settings of this recording (the options window may have changed them);
            // file, fps / OFFLINE and the pixel format stay as given at start.
            let mut o = opts();
            (o.file, o.fps, o.offline, o.format) = (self.o.file.clone(), self.o.fps, self.o.offline, self.o.format.clone());
            let same = |a: &Opts, b: &Opts| (&a.codec, &a.encoder, a.crf, &a.preset, a.preset_set, &a.ffmpeg_args) == (&b.codec, &b.encoder, b.crf, &b.preset, b.preset_set, &b.ffmpeg_args);
            if !same(&o, &self.o) {
                self.enc = encoder_args(&o);
                self.codec = pick_encoder(&self.ff, &o, &self.enc, self.table.get());
            }
            self.o = o;
            let Some(ff) = self.ff.clone() else {
                println!("{}", ffmpeg_missing_block(&self.ff_searched, std::env::current_exe().ok().as_deref().and_then(Path::parent)));
                self.note("RECORDING UNAVAILABLE: NO FFMPEG.EXE  WINGET INSTALL FFMPEG, OR COPY FFMPEG.EXE INTO BIN".into());
                return;
            };
            let (enc_name, enc_args) = match &self.enc {
                Ok(e) => e.clone(),
                Err(e) => {
                    println!("906 RECORD: {e}; K ignored");
                    self.note(format!("REFUSED: {e}"));
                    return;
                }
            };
            self.count += 1;
            let file = match &self.o.file {
                Some(f) if self.count == 1 => f.clone(),
                Some(f) => f.with_file_name(format!("{}-{:03}.{}", f.file_stem().and_then(|s| s.to_str()).unwrap_or("record"), self.count, f.extension().and_then(|s| s.to_str()).unwrap_or("mp4"))),
                None => self.out.join("recordings").join(format!("record-{}-{:03}.mp4", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()), self.count)),
            };
            if let Some(d) = file.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let (tx, rx) = channel::<Job>();
            let cnt = Arc::new(Counters::default());
            // Audio: wanted from the start (the mixer may start on the first player tick); the writer
            // adds the track if the mixer declared itself (sound `audio_source`) by the first
            // captured frame.
            let audio = self.o.audio.then(|| {
                let (atx, arx) = std::sync::mpsc::sync_channel::<AudioBlock>(AUDIO_QUEUE);
                *AUDIO_TX.lock().unwrap() = Some(atx);
                AUDIO_DROPS.store(0, Relaxed);
                AUDIO_WANTED.store(if self.o.offline { 2 } else { 1 }, Relaxed);
                arx
            });
            let audio_note = if self.o.audio { format!("audio AAC {} kbit/s if a mixer runs", self.o.audio_bitrate / 1000) } else { "audio off".into() };
            let w = Writer { ff, file: file.clone(), codec: self.codec.clone(), enc_name, enc_args, offline: self.o.offline, audio, audio_bitrate: self.o.audio_bitrate, fps: self.o.fps, size: self.size, row: self.row, nv12: self.o.format == "nv12", slots: self.slots.clone(), free: self.free_tx.clone(), cnt: cnt.clone() };
            let writer = std::thread::Builder::new().name("906 record writer".into()).spawn(move || w.run(rx)).ok();
            println!("906 RECORD start {} (encoder {}; {} {}x{} {} fps, {}; {audio_note}; K stops)", file.display(), self.encoder_label(), self.o.format, self.size[0], self.size[1], self.o.fps, if self.o.offline { "OFFLINE: every frame, fixed 1/fps clock" } else { "LIVE: wall clock, frames dropped or repeated" });
            println!("906 RECORD settings: {}", self.o.from.join(", "));
            page::update(|s| s.live = true);
            self.session = Some(Session { file, tx, writer, started: None, start_ms: 0., last_k: None, dropped: 0, skipped: 0, waited_ms: 0., warm_skipped: 0, cnt });
            self.mean.reset(); // A new session starts a new frame pair
            if super::phase::wanted_now(self.o.offline) {
                println!("906 RECORD grassmouse: LIVE with SMAA T2x: each video frame is the linear-light mean of the two newest presented frames (both jitter phases; one-frame picks jump on swaying grass); {}=0 off", super::phase::ENV);
            }
            self.warm();
        }
        fn end(&mut self) {
            let Some(mut s) = self.session.take() else { return };
            page::update(|st| st.live = false);
            AUDIO_WANTED.store(0, Relaxed);
            *AUDIO_TX.lock().unwrap() = None; // the writer drains what was pushed, then the audio channel closes
            drop(s.tx); // the writer ends after the last in-flight slot's callback
            let started = s.started.map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.);
            // The writer thread finishes the file; its report is collected in `finish` (or here
            // when it is already done) so the frame thread never waits for ffmpeg.
            let h = s.writer.take();
            let cnt = s.cnt.clone();
            let base = json!({"file":s.file.display().to_string(),"mode":if self.o.offline {"offline"} else {"live"},"fps":self.o.fps,"format":self.o.format,"size":self.size,"frame_bytes":self.frame_bytes,"start_ms_after_viewer_t0":s.start_ms,"session_seconds_wall":started,"captured":cnt.captured.load(Relaxed),"dropped_ring_full":s.dropped,"skipped_above_output_fps":s.skipped,"offline_wait_ms":s.waited_ms,"skipped_while_warming":s.warm_skipped});
            println!("906 RECORD stop {}: captured {} dropped {} (ring full) skipped {} (above {} fps) {} (warming) in {:.1} s; the writer finishes the file", s.file.display(), cnt.captured.load(Relaxed), s.dropped, s.skipped, self.o.fps, s.warm_skipped, started);
            let shown = |p: Option<&std::ffi::OsStr>| p.map_or(String::new(), |n| n.to_string_lossy().into_owned());
            self.note(format!("STOPPED  {:.1} S  WRITING {}/{}", started, shown(s.file.parent().and_then(Path::file_name)), shown(s.file.file_name())));
            self.reports.push(json!({"base":base,"writer":Value::Null}));
            let i = self.reports.len() - 1;
            PENDING.lock().unwrap().push((i, h));
        }
        fn reclaim(&mut self) {
            while let Ok(i) = self.free_rx.try_recv() {
                self.free.push(i);
            }
        }
        /// Inside the present closure, after the HUD/skill bar were encoded onto `swap`.
        pub fn capture(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, enc: &mut wgpu::CommandEncoder, swap: &wgpu::Texture, window: &crate::win32::Window) {
            self.board_tick();
            if self.session.is_none() || self.codec.get().is_some_and(|c| c.is_none()) {
                if self.session.is_some() {
                    let name = if self.o.encoder == "auto" { "auto (nvenc and the x264 fallback)" } else { self.enc.as_ref().map_or("?", |e| e.0.as_str()) };
                    println!("906 RECORD: encoder {name} ({} {}) is not in {}; recording stopped (nothing else is chosen silently: use --record-encoder / --record-codec, D2R_RECORD_*, or another ffmpeg via D2R_FFMPEG)", self.o.codec, self.o.encoder, self.ff.as_ref().map_or("?".into(), |p| p.display().to_string()));
                    self.end();
                    self.note(format!("STOPPED: NO WORKING ENCODER {} IN THIS FFMPEG  SEE THE CONSOLE", self.o.encoder));
                }
                return;
            }
            let output = [swap.width(), swap.height()];
            if output != self.output_size {
                eprintln!("906 RECORD: swap extent {output:?}, expected {:?}; recording stopped", self.output_size);
                self.end();
                self.note("STOPPED: OUTPUT SIZE CHANGED  SEE THE CONSOLE".into());
                return;
            }
            let t = Instant::now();
            self.reclaim();
            if let Some(s) = self.session.as_ref().filter(|s| s.cnt.failed.load(Relaxed)) {
                println!("906 RECORD: the encoder stopped ({}, see its .ffmpeg.log); recording off", s.file.display());
                let log = s.file.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
                self.end();
                self.note(format!("STOPPED: THE ENCODER FAILED  SEE {log}.FFMPEG.LOG"));
                return;
            }
            // Not ready yet -> skip this frame (the session clock starts at the first
            // captured frame, so the video has no gap; OFFLINE holds the viewer clock meanwhile).
            if self.warming && (self.slots.get().is_none() || self.gpu.get().is_none()) {
                if let Some(s) = self.session.as_mut() {
                    s.warm_skipped += 1;
                }
                return;
            }
            let offline = self.o.offline;
            let fps = self.o.fps as f64;
            let t0 = self.t0;
            // Every presented frame of a LIVE T2x session joins the frame pair, also the
            // frames the slot rule below skips (super::phase).
            let mean = super::phase::wanted_now(offline);
            if mean {
                let [w, h] = self.size;
                let src = self.capture_rgba8.rgba8(device, queue, enc, swap);
                self.mean.push(device, enc, src, wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 });
            } else {
                self.mean.reset();
            }
            let s = self.session.as_mut().unwrap();
            let now = Instant::now();
            let started = *s.started.get_or_insert_with(|| {
                s.start_ms = (now - t0).as_secs_f64() * 1000.;
                now
            });
            let k = if offline { s.last_k.map_or(0, |k| k + 1) } else { super::phase::live_slot((now - started).as_secs_f64(), fps) };
            if !offline && s.last_k.is_some_and(|l| k <= l) {
                s.skipped += 1;
                return;
            }
            if offline && self.free.is_empty() {
                // OFFLINE: wait for a slot (the GPU finishes, the callback fires, the writer returns it).
                let tw = Instant::now();
                while self.free.is_empty() {
                    let _ = device.poll(wgpu::PollType::Wait { submission_index: None, timeout: Some(Duration::from_millis(50)) });
                    if let Ok(i) = self.free_rx.recv_timeout(Duration::from_millis(50)) {
                        self.free.push(i);
                    }
                    if s.cnt.failed.load(Relaxed) {
                        return;
                    }
                }
                s.waited_ms += tw.elapsed().as_secs_f64() * 1000.;
            }
            let Some(slot) = self.free.pop() else {
                s.dropped += 1;
                return;
            };
            s.last_k = Some(k);
            s.cnt.captured.fetch_add(1, Relaxed);
            let [w, h] = self.size;
            let extent = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
            let fb = self.frame_bytes;
            let dst = &self.slots.get_or_init(|| make_slots(device, fb))[slot].buf;
            let nv12 = self.nv12;
            let pointer = window.capture_cursor();
            // The two-phase mean (pushed above) instead of this frame alone.
            let swap = match mean.then(|| self.mean.mean(enc)).flatten() {
                Some(mean) => mean,
                None => self.capture_rgba8.rgba8(device, queue, enc, swap), // Rgba16Float linear -> RGBA8 (AUTHORED); SDR: the swap itself
            };
            match self.gpu.get_or_init(|| nv12.then(|| Gpu::new(device, [w, h]))) {
                Some(g) => {
                    enc.copy_texture_to_texture(swap.as_image_copy(), g.tex.as_image_copy(), extent);
                    if let Some(pointer) = &pointer {
                        self.cursor.draw(device, queue, enc, &g.tex, pointer);
                    }
                    {
                        let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("record nv12"), timestamp_writes: None });
                        pass.set_pipeline(&g.pipe);
                        pass.set_bind_group(0, &g.bind, &[]);
                        pass.dispatch_workgroups((w / 4).div_ceil(8), (h / 2).div_ceil(8), 1);
                    }
                    enc.copy_buffer_to_buffer(&g.nv12, 0, dst, 0, self.frame_bytes);
                }
                None => {
                    let source = match &pointer {
                        Some(pointer) => self.cursor.copy_with_pointer(device, queue, enc, swap, extent, pointer),
                        None => swap,
                    };
                    enc.copy_texture_to_buffer(
                        source.as_image_copy(),
                        wgpu::TexelCopyBufferInfo { buffer: dst, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(self.row), rows_per_image: Some(h) } },
                        extent,
                    );
                }
            }
            let tx = s.tx.clone();
            enc.map_buffer_on_submit(dst, wgpu::MapMode::Read, .., move |r| {
                let _ = tx.send(Job { slot, k, ok: r.is_ok(), origin: started });
            });
            if offline {
                self.offline_frames += 1;
            }
            self.capture_ms.push(t.elapsed().as_secs_f64() * 1000.);
        }
        /// Ends a running session and waits for every writer (end of the run; not per frame).
        pub fn finish(&mut self, device: &wgpu::Device, out: &Path) -> Option<Value> {
            self.end();
            let pending: Vec<_> = std::mem::take(&mut *PENDING.lock().unwrap());
            if pending.is_empty() && self.reports.is_empty() {
                return None;
            }
            for (i, h) in pending {
                // In-flight callbacks fire on poll; then the writer closes ffmpeg's input and waits for it.
                let _ = device.poll(wgpu::PollType::wait_indefinitely());
                if let Some(h) = h {
                    if let Ok(v) = h.join() {
                        self.reports[i]["writer"] = v;
                    }
                }
            }
            let mut c = self.capture_ms.clone();
            c.sort_by(|a, b| a.total_cmp(b));
            let q = |p: f64| c.get(((c.len() as f64 - 1.) * p).round() as usize).copied().unwrap_or(f64::NAN);
            let r = json!({"sessions":self.reports,"ring":RING,"frame_bytes":self.frame_bytes,"capture_cpu_ms":{"n":c.len(),"p50":q(0.5),"p99":q(0.99),"max":c.last()},
                "authored":"video host recording tool: NV12 BT.709 limited range (2x2 average chroma), codec settings in record.rs; not game behaviour"});
            let _ = std::fs::write(out.join("RECORD.json"), serde_json::to_vec_pretty(&r).unwrap_or_default());
            for s in &self.reports {
                println!("906 RECORD {}", s);
            }
            Some(r)
        }
        pub fn hud_line(&self) -> Option<String> {
            match &self.session {
                Some(s) => Some(format!("REC {} {} (K STOP)  CAPTURED {} DROPPED {}", if self.o.offline { "OFFLINE" } else { "LIVE" }, self.encoder_label().to_ascii_uppercase(), s.cnt.captured.load(Relaxed), s.dropped)),
                // A refused K, an encoder stop or the file being written, for NOTICE_S seconds.
                None => self.notice.as_ref().and_then(|(m, at)| super::notice_row(m, at.elapsed().as_secs_f32())),
            }
        }
        /// Once per presented frame: when the options store generation or the probe state
        /// changed, recompute the page's "next recording" (one store read lock, nothing else).
        fn board_tick(&mut self) {
            let generation = d2r_ui::options::store::global().and_then(|g| g.read().ok().map(|s| s.generation())).unwrap_or(0);
            let seen = (generation, self.table.get().is_some());
            if self.board_seen == Some(seen) {
                return;
            }
            self.board_seen = Some(seen);
            let next = match resolve_layer(&CLI.lock().unwrap().clone().unwrap_or_default(), &store_layer) {
                Ok(o) => next_text(&o, self.ff.is_some(), self.table.get().map(Vec::as_slice)),
                Err(e) => Err(e),
            };
            page::update(|s| s.next = Some(next));
        }
        /// The encoder sessions use: the probed choice, "probing" while the probe runs, "none".
        fn encoder_label(&self) -> String {
            match self.codec.get() {
                Some(Some((n, _))) => n.clone(),
                Some(None) => "none".into(),
                None => format!("probing ({})", self.o.encoder),
            }
        }
    }

    static PENDING: Mutex<Vec<(usize, Option<std::thread::JoinHandle<Value>>)>> = Mutex::new(Vec::new());

    struct Writer {
        ff: PathBuf,
        file: PathBuf,
        codec: Arc<OnceLock<Option<(String, Vec<String>)>>>,
        /// The requested encoder until the probe is done, then the chosen one.
        enc_name: String,
        enc_args: Vec<String>,
        offline: bool,
        /// (rate, channels, blocks) when the recording has an audio track.
        audio: Option<Receiver<AudioBlock>>,
        audio_bitrate: u32,
        fps: u32,
        size: [u32; 2],
        row: u32,
        nv12: bool,
        slots: Arc<OnceLock<Vec<Slot>>>,
        free: Sender<usize>,
        cnt: Arc<Counters>,
    }
    impl Writer {
        fn run(mut self, rx: Receiver<Job>) -> Value {
            let t_start = Instant::now();
            // The probe started with the recorder; wait for it here (never on the frame thread).
            let codec = loop {
                if let Some(c) = self.codec.get() {
                    break c.clone();
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            let Some((codec, args)) = codec else {
                self.cnt.failed.store(true, Relaxed);
                for j in rx {
                    self.give_back(j.slot, j.ok);
                }
                return json!({"error":format!("encoder {} not in this ffmpeg", self.enc_name)});
            };
            // auto: the probe's choice (nvenc or the x264 fallback) replaces the requested block.
            (self.enc_name, self.enc_args) = (codec.clone(), args);
            // The tracks are fixed in the stream header: wait for the first captured frame (the
            // mixer has had its first tick by then).
            let Ok(first_job) = rx.recv() else {
                return json!({"error":"no frame was captured"});
            };
            let src = *AUDIO_SRC.lock().unwrap();
            let arx = match (self.audio.take(), src) {
                (Some(rx), Some((rate, ch))) => {
                    println!("906 RECORD audio: {rate} Hz {ch} ch from the mixer -> AAC {} kbit/s", self.audio_bitrate / 1000);
                    Some((rate, ch, rx))
                }
                (Some(_), None) => {
                    println!("906 RECORD audio: none (no mixer declared itself by the first frame: build without map-audio, or audio off)");
                    AUDIO_WANTED.store(0, Relaxed);
                    *AUDIO_TX.lock().unwrap() = None;
                    None
                }
                (None, _) => None,
            };
            let log = self.file.with_extension("ffmpeg.log");
            let [w, h] = self.size;
            let mut cmd = std::process::Command::new(&self.ff);
            no_window(&mut cmd);
            // Raw frames go through the pipe once each, in Matroska (V_UNCOMPRESSED, NV12/RGBA fourcc)
            // with their capture timestamps; ffmpeg's constant-rate output repeats the frames LIVE
            // mode could not capture (b1: piping every repeat cost 0.75 GB/s at 4K).
            cmd.args(["-hide_banner", "-loglevel", "warning", "-nostats", "-f", "matroska"]);
            // Colour tags on the input (they reach the encoder through the frames) and the output.
            let tags = ["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709", "-color_range", "tv"];
            if self.nv12 {
                cmd.args(tags);
            }
            cmd.args(["-i", "pipe:0"]);
            cmd.args(&self.enc_args);
            if self.nv12 {
                cmd.args(tags);
            }
            if arx.is_some() {
                cmd.args(["-c:a", "aac", "-b:a", &self.audio_bitrate.to_string()]);
            }
            cmd.args(["-fps_mode", "cfr", "-r", &self.fps.to_string(), "-movflags", "+faststart", "-y"]).arg(&self.file);
            println!("906 RECORD ffmpeg: {}", show(&cmd));
            cmd.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null());
            cmd.stderr(std::fs::File::create(&log).map(std::process::Stdio::from).unwrap_or(std::process::Stdio::null()));
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    println!("906 RECORD: ffmpeg did not start: {e}");
                    self.cnt.failed.store(true, Relaxed);
                    self.give_back(first_job.slot, first_job.ok);
                    for j in rx {
                        self.give_back(j.slot, j.ok);
                    }
                    return json!({"error":format!("ffmpeg start: {e}"),"ffmpeg_command":show(&cmd)});
                }
            };
            let mut stdin = child.stdin.take();
            let frame = if self.nv12 { w as u64 * h as u64 * 3 / 2 } else { w as u64 * h as u64 * 4 };
            if let Some(p) = stdin.as_mut() {
                if p.write_all(&mkv::header(w, h, if self.nv12 { b"NV12" } else { b"RGBA" }, arx.as_ref().map(|a| (a.0, a.1)))).is_err() {
                    self.cnt.failed.store(true, Relaxed);
                }
            }
            let mut first: Option<u64> = None;
            let mut last: Option<u64> = None;
            let mut out_frames = 0u64;
            let mut bytes = 0u64;
            let mut au = arx.map(|(rate, ch, rx)| (AudioTrack::new(rate, ch, self.offline), rx));
            let mut origin: Option<Instant> = None;
            let mut pending = Some(first_job);
            loop {
                let j = match pending.take().map(Ok).unwrap_or_else(|| rx.recv_timeout(Duration::from_millis(20))) {
                    Ok(j) => Some(j),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                };
                if let Some(j) = &j {
                    origin.get_or_insert(j.origin);
                }
                // Audio blocks go out as they arrive (each its own cluster with its timestamp).
                if let (Some((t, arx)), Some(o), Some(p)) = (au.as_mut(), origin, stdin.as_mut()) {
                    while let Ok(b) = arx.try_recv() {
                        if !self.cnt.failed.load(Relaxed) && !t.write(p, b, o) {
                            self.cnt.failed.store(true, Relaxed);
                        }
                    }
                }
                let Some(j) = j else { continue };
                if j.ok && !self.cnt.failed.load(Relaxed) {
                    let t = Instant::now();
                    let n = last.map_or(1, |l| j.k.saturating_sub(l).max(1));
                    let buf = &self.slots.get().expect("slots exist once a frame was captured")[j.slot].buf;
                    let ok = match buf.slice(..).get_mapped_range() {
                        Ok(view) => {
                            let k0 = *first.get_or_insert(j.k);
                            let us = (j.k - k0) * 1_000_000 / self.fps as u64;
                            match stdin.as_mut() {
                                Some(p) => {
                                    p.write_all(&mkv::cluster(us, frame)).is_ok()
                                        && if self.nv12 || self.row == w * 4 {
                                            p.write_all(&view[..frame as usize]).is_ok()
                                        } else {
                                            (0..h as usize).all(|y| p.write_all(&view[y * self.row as usize..][..w as usize * 4]).is_ok())
                                        }
                                }
                                None => false,
                            }
                        }
                        Err(_) => false,
                    };
                    if !ok {
                        self.cnt.failed.store(true, Relaxed);
                    }
                    out_frames += n;
                    bytes += frame;
                    self.cnt.written.fetch_add(1, Relaxed);
                    self.cnt.repeated.fetch_add(n - 1, Relaxed);
                    self.cnt.write_us.fetch_add(t.elapsed().as_micros() as u64, Relaxed);
                    last = Some(j.k);
                }
                self.give_back(j.slot, j.ok);
            }
            if let (Some((t, arx)), Some(p)) = (au.as_mut(), stdin.as_mut()) {
                let o = origin.unwrap_or_else(Instant::now);
                while let Ok(b) = arx.try_recv() {
                    if !self.cnt.failed.load(Relaxed) && !t.write(p, b, o) {
                        self.cnt.failed.store(true, Relaxed);
                    }
                }
            }
            drop(stdin.take());
            let t_close = Instant::now();
            let status = child.wait().ok().and_then(|s| s.code());
            let size = std::fs::metadata(&self.file).map_or(0, |m| m.len());
            let secs = out_frames as f64 / self.fps as f64;
            let written = self.cnt.written.load(Relaxed);
            let audio = au.as_ref().map(|(t, _)| t.report());
            let v = json!({"codec":codec,"encoder_args":self.enc_args,"audio":audio,"ffmpeg_exit":status,"output_frames":out_frames,"video_seconds":secs,"written":written,"repeated":self.cnt.repeated.load(Relaxed),"repeats_by":"ffmpeg -fps_mode cfr (each captured frame piped once with its timestamp)",
                "file_bytes":size,"bitrate_mbit_s":if secs > 0. { size as f64 * 8. / secs / 1e6 } else { 0. },"raw_bytes_piped":bytes,
                "write_ms_mean":if written > 0 { self.cnt.write_us.load(Relaxed) as f64 / written as f64 / 1000. } else { 0. },
                "encoder_tail_ms":t_close.elapsed().as_secs_f64() * 1000.,"writer_seconds":t_start.elapsed().as_secs_f64(),"failed":self.cnt.failed.load(Relaxed),"ffmpeg_log":self.file.with_extension("ffmpeg.log").display().to_string()});
            println!("906 RECORD file {}: {} ({out_frames} frames, {secs:.1} s, {:.1} MB, {:.1} Mbit/s, ffmpeg exit {status:?})", self.file.display(), codec, size as f64 / 1e6, if secs > 0. { size as f64 * 8. / secs / 1e6 } else { 0. });
            v
        }
        fn give_back(&self, slot: usize, mapped: bool) {
            if let (true, Some(sl)) = (mapped, self.slots.get()) {
                sl[slot].buf.unmap();
            }
            let _ = self.free.send(slot);
        }
    }

    /// The audio track inside the writer: maps the mixer's sample clock to the session's video time,
    /// fills gaps in the sample clock with silence, trims overlaps.
    struct AudioTrack {
        rate: u32,
        ch: u16,
        offline: bool,
        /// (sample-clock index at video time a0, a0 in microseconds)
        base: Option<(u64, u64)>,
        next: u64,
        blocks: u64,
        frames: u64,
        gap_frames: u64,
        overlap_frames: u64,
        lead_trim_frames: u64,
    }
    impl AudioTrack {
        fn new(rate: u32, ch: u16, offline: bool) -> Self {
            Self { rate, ch, offline, base: None, next: 0, blocks: 0, frames: 0, gap_frames: 0, overlap_frames: 0, lead_trim_frames: 0 }
        }
        fn us(&self, frame: u64) -> u64 {
            let (f0, a0) = self.base.unwrap_or((frame, 0));
            a0 + (frame - f0) * 1_000_000 / self.rate as u64
        }
        fn put(&mut self, p: &mut impl Write, first: u64, pcm: &[f32]) -> bool {
            let n = (pcm.len() / self.ch as usize) as u64;
            if n == 0 {
                return true;
            }
            let bytes: Vec<u8> = pcm[..n as usize * self.ch as usize].iter().flat_map(|x| x.to_le_bytes()).collect();
            let ok = p.write_all(&mkv::cluster_track(2, self.us(first), bytes.len() as u64)).is_ok() && p.write_all(&bytes).is_ok();
            self.blocks += 1;
            self.frames += n;
            self.next = first + n;
            ok
        }
        /// `origin`: the session's video time 0. OFFLINE: the first block starts at video time 0
        /// (both start with the session's first frame step). LIVE: the first block is placed at its
        /// push time on the wall clock (AUTHORED; about one block of error).
        fn write(&mut self, p: &mut impl Write, b: AudioBlock, origin: Instant) -> bool {
            let ch = self.ch as usize;
            let (mut first, mut pcm) = (b.first, &b.pcm[..]);
            if self.base.is_none() {
                let a0 = if self.offline { 0 } else { b.at.saturating_duration_since(origin).as_micros() as u64 };
                // Pushed before video time 0 (LIVE): drop the part before it.
                let lead = if self.offline || b.at >= origin { 0 } else { ((origin - b.at).as_secs_f64() * self.rate as f64) as u64 };
                let lead = lead.min((pcm.len() / ch) as u64);
                self.lead_trim_frames += lead;
                first += lead;
                pcm = &pcm[lead as usize * ch..];
                self.base = Some((first, a0));
                self.next = first;
            }
            if first < self.next {
                let skip = (self.next - first).min((pcm.len() / ch) as u64);
                self.overlap_frames += skip;
                first += skip;
                pcm = &pcm[skip as usize * ch..];
            }
            if first > self.next {
                // A block the mixer's tap or our queue dropped: silence (at most 10 s per gap, AUTHORED).
                let gap = (first - self.next).min(10 * self.rate as u64);
                self.gap_frames += first - self.next;
                let at = first - gap;
                let silence = vec![0f32; gap as usize * ch];
                if !self.put(p, at, &silence) {
                    return false;
                }
            }
            self.put(p, first, pcm)
        }
        fn report(&self) -> Value {
            json!({"rate":self.rate,"channels":self.ch,"blocks":self.blocks,"frames":self.frames,"seconds":self.frames as f64 / self.rate as f64,
                "gap_frames_filled_with_silence":self.gap_frames,"overlap_frames_dropped":self.overlap_frames,"lead_frames_before_video_start":self.lead_trim_frames,
                "queue_full_drops":AUDIO_DROPS.load(Relaxed),"start":if self.offline {"offline: video time 0"} else {"live: push time on the wall clock (AUTHORED)"}})
        }
    }

    /// Minimal Matroska writer for the ffmpeg pipe: one video track, one cluster per frame,
    /// microsecond timestamps. Element IDs from the Matroska specification (RFC 9559).
    mod mkv {
        fn size(n: u64) -> Vec<u8> {
            match (1..=8u32).find(|l| n < (1u64 << (7 * l)) - 1) {
                Some(l) => ((1u64 << (7 * l)) | n).to_be_bytes()[8 - l as usize..].to_vec(),
                None => vec![0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
            }
        }
        fn el(id: &[u8], payload: &[u8]) -> Vec<u8> {
            [id, &size(payload.len() as u64), payload].concat()
        }
        fn uint(id: &[u8], v: u64) -> Vec<u8> {
            let b = v.to_be_bytes();
            let skip = (v.leading_zeros() / 8).min(7) as usize;
            el(id, &b[skip..])
        }
        fn float(id: &[u8], v: f64) -> Vec<u8> {
            el(id, &v.to_be_bytes())
        }
        /// Track 1: raw video (fourcc). Track 2 (optional): interleaved f32 PCM (`A_PCM/FLOAT/IEEE`).
        pub fn header(w: u32, h: u32, fourcc: &[u8; 4], audio: Option<(u32, u16)>) -> Vec<u8> {
            let ebml = el(&[0x1a, 0x45, 0xdf, 0xa3], &[uint(&[0x42, 0x86], 1), uint(&[0x42, 0xf7], 1), uint(&[0x42, 0xf2], 4), uint(&[0x42, 0xf3], 8), el(&[0x42, 0x82], b"matroska"), uint(&[0x42, 0x87], 4), uint(&[0x42, 0x85], 2)].concat());
            // Segment of unknown size (a live stream).
            let segment = vec![0x18, 0x53, 0x80, 0x67, 0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];
            let info = el(&[0x15, 0x49, 0xa9, 0x66], &[uint(&[0x2a, 0xd7, 0xb1], 1000), el(&[0x4d, 0x80], b"d2rvs record1141"), el(&[0x57, 0x41], b"d2rvs record1141")].concat());
            let video = el(&[0xe0], &[uint(&[0xb0], w as u64), uint(&[0xba], h as u64), el(&[0x2e, 0xb5, 0x24], fourcc)].concat());
            let track = el(&[0xae], &[uint(&[0xd7], 1), uint(&[0x73, 0xc5], 1), uint(&[0x83], 1), uint(&[0x9c], 0), el(&[0x86], b"V_UNCOMPRESSED"), video].concat());
            let mut entries = track;
            if let Some((rate, ch)) = audio {
                let a = el(&[0xe1], &[float(&[0xb5], rate as f64), uint(&[0x9f], ch as u64), uint(&[0x62, 0x64], 32)].concat());
                entries.extend(el(&[0xae], &[uint(&[0xd7], 2), uint(&[0x73, 0xc5], 2), uint(&[0x83], 2), uint(&[0x9c], 0), el(&[0x86], b"A_PCM/FLOAT/IEEE"), a].concat()));
            }
            let tracks = el(&[0x16, 0x54, 0xae, 0x6b], &entries);
            [ebml, segment, info, tracks].concat()
        }
        /// Cluster header up to the frame bytes, which the caller writes next (`frame` bytes).
        pub fn cluster(us: u64, frame: u64) -> Vec<u8> {
            cluster_track(1, us, frame)
        }
        /// The same for track 1 or 2 (`len` payload bytes follow).
        pub fn cluster_track(track: u8, us: u64, frame: u64) -> Vec<u8> {
            let ts = uint(&[0xe7], us);
            let block = [&[0xa3][..], &size(4 + frame), &[0x80 | track, 0x00, 0x00, 0x80]].concat();
            [&[0x1f, 0x43, 0xb6, 0x75][..], &size(ts.len() as u64 + block.len() as u64 + frame), &ts, &block].concat()
        }
        #[cfg(test)]
        pub fn sizes_for_test() -> Vec<Vec<u8>> {
            vec![size(0), size(126), size(127), size(12_441_600)]
        }
    }

    #[cfg(test)]
    mod recopts_tests {
        use super::{Cli, arg_into, encoder_args, page, pick_from_table, resolve, resolve_layer};
        use d2r_ui::options::store::{MemBackend, Store};
        use serde_json::json;

        fn store_with(vals: &[(&str, serde_json::Value)]) -> Store {
            let mut s = Store::load(Box::new(MemBackend::default()), |_| None);
            for (id, v) in vals {
                s.set(id, v.clone()); // true only when the value changed (a default stays as it was)
                assert_eq!(&s.get(id), v, "{id}");
            }
            s
        }

        /// The argument block built from the options store equals the one built from the
        /// same command-line flags (as_flags -> arg -> Cli -> resolve -> encoder_args), audio included.
        #[test]
        fn recopts_store_block_equals_the_same_cli_flags() {
            for vals in [
                vec![(page::ids::ENCODER, json!("nvenc")), (page::ids::CODEC, json!("h265")), (page::ids::QUALITY, json!(24)), (page::ids::PRESET, json!("slow")), (page::ids::AUDIO, json!(false)), (page::ids::AUDIO_BITRATE, json!(256))],
                vec![(page::ids::ENCODER, json!("sw")), (page::ids::CODEC, json!("h264")), (page::ids::QUALITY, json!(20)), (page::ids::PRESET, json!("veryfast"))],
                vec![(page::ids::FFMPEG_ARGS, json!("-c:v libx264 -preset slow -crf 16"))],
                vec![],
            ] {
                let s = store_with(&vals);
                let flags = page::as_flags(&s);
                let mut cli = Cli::default();
                for f in flags.chunks(2) {
                    assert_eq!(arg_into(&mut cli, &f[0], &f[1]), Ok(Some(2)), "{f:?}");
                }
                let by_flags = resolve(&cli, &|_| None).unwrap();
                let by_store = resolve_layer(&Cli::default(), &|flag| page::lookup_in(&s, flag, &|_| None)).unwrap();
                assert_eq!(encoder_args(&by_store), encoder_args(&by_flags), "{vals:?}");
                assert_eq!((by_store.audio, by_store.audio_bitrate), (by_flags.audio, by_flags.audio_bitrate), "{vals:?}");
            }
            let s = store_with(&[(page::ids::ENCODER, json!("nvenc")), (page::ids::CODEC, json!("h265")), (page::ids::QUALITY, json!(24)), (page::ids::PRESET, json!("slow")), (page::ids::AUDIO, json!(false)), (page::ids::AUDIO_BITRATE, json!(256))]);
            let o = resolve_layer(&Cli::default(), &|flag| page::lookup_in(&s, flag, &|_| None)).unwrap();
            assert_eq!(encoder_args(&o).unwrap().1, ["-c:v", "hevc_nvenc", "-preset", "p6", "-tune", "hq", "-rc", "vbr", "-cq", "24", "-b:v", "0", "-spatial-aq", "1", "-tag:v", "hvc1"]);
            assert_eq!((o.audio, o.audio_bitrate), (false, 256_000));
            assert!(o.from.iter().any(|f| f.contains("options window (record.quality)")), "{:?}", o.from);
            // the command line still wins over the store
            let cli = Cli { crf: Some(30), ..Default::default() };
            assert_eq!(resolve_layer(&cli, &|flag| page::lookup_in(&s, flag, &|_| None)).unwrap().crf, 30);
            // an environment value comes before the store
            let o = resolve_layer(&Cli::default(), &|flag| page::lookup_in(&s, flag, &|e| (e == "D2R_RECORD_CRF").then(|| "12".to_string()))).unwrap();
            assert_eq!(o.crf, 12);
        }

        /// The page's mirrors agree with the recorder (`auto` = the nvenc block in `encoder_args`).
        #[test]
        fn recopts_page_mirrors_agree() {
            for c in page::CODECS {
                for e in page::ENCODERS {
                    assert_eq!(page::encoder_name(c, e), super::encoder_name(c, if *e == "auto" { "nvenc" } else { *e }), "{c} {e}");
                }
            }
            for p in page::PRESETS {
                assert_eq!(Ok(page::nvenc_preset(p)), super::nvenc_preset(p), "{p}");
            }
        }

        /// The probe table decides: auto falls back when nvenc does not open; an explicit encoder that
        /// does not open refuses K with the probe's reason.
        #[test]
        fn recopts_probe_table_picks() {
            let t = vec![("h264_nvenc".to_string(), Err("no NVENC".to_string())), ("libx264".to_string(), Ok(())), ("hevc_nvenc".to_string(), Ok(()))];
            let auto = resolve(&Cli { codec: Some("h264".into()), ..Default::default() }, &|_| None).unwrap();
            assert_eq!(pick_from_table(&auto, &t).unwrap().unwrap().0, "libx264");
            // hevc26: the default (HEVC, auto) falls back to libx264 when hevc_nvenc does not open.
            let t2 = vec![("hevc_nvenc".to_string(), Err("no NVENC".to_string())), ("libx264".to_string(), Ok(())), ("libx265".to_string(), Ok(()))];
            let (name, args) = pick_from_table(&resolve(&Cli::default(), &|_| None).unwrap(), &t2).unwrap().unwrap();
            assert_eq!((name.as_str(), &args[2..]), ("libx264", &["-preset", "veryfast", "-crf", "26", "-pix_fmt", "yuv420p"].map(String::from)[..]));
            let nv = resolve(&Cli { encoder: Some("nvenc".into()), codec: Some("h264".into()), ..Default::default() }, &|_| None).unwrap();
            assert_eq!(pick_from_table(&nv, &t), Err("no NVENC".to_string()));
            let hevc = resolve(&Cli { codec: Some("h265".into()), ..Default::default() }, &|_| None).unwrap();
            assert_eq!(pick_from_table(&hevc, &t).unwrap().unwrap().0, "hevc_nvenc");
            let x265 = resolve(&Cli { codec: Some("h265".into()), encoder: Some("sw".into()), ..Default::default() }, &|_| None).unwrap();
            assert_eq!(pick_from_table(&x265, &t), Ok(None), "not in the table: probed as before");
        }
    }

    #[cfg(test)]
    mod recwarm_tests {
        #[test]
        fn recwarm_warm_thread_switch() {
            use super::warm_switch;
            assert!(warm_switch(None) && warm_switch(Some("1")) && warm_switch(Some("on")));
            assert!(!warm_switch(Some("0")) && !warm_switch(Some(" OFF ")) && !warm_switch(Some("false")) && !warm_switch(Some("no")));
        }
    }

    #[cfg(test)]
    mod rechud_tests {
        #[test]
        fn rechud_key_hint_switch_and_notice_row() {
            assert!(super::super::hint_on(None) && super::super::hint_on(Some("1")) && !super::super::hint_on(Some("0")) && !super::super::hint_on(Some(" 0 ")));
            assert_eq!(super::super::key_hint(), std::env::var("D2R_HUD_REC_KEY").ok().filter(|v| v.trim() == "0").map_or(Some("{K} REC"), |_| None));
            assert_eq!(super::super::notice_row("REFUSED: X", 0.5).as_deref(), Some("REC REFUSED: X"));
            assert_eq!(super::super::notice_row("REFUSED: X", super::super::NOTICE_S), None);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{Cli, PreparedExtent, encoder_args, find_ffmpeg_in, resolve};

        #[test]
        fn recording_layout_supports_full_size_and_an_odd_height() {
            let limits = wgpu::Limits::default();
            let native = PreparedExtent::for_resize([3840, 2160], true, &limits).unwrap();
            assert_eq!(native.size, [3840, 2160]);
            assert_eq!(native.frame_bytes, 12_441_600);
            assert!(native.nv12);

            let output = [1584, 891];
            let nv12 = PreparedExtent::for_resize(output, true, &limits).unwrap();
            assert_eq!(nv12.output, output);
            assert_eq!(nv12.size, [1584, 890]);
            assert_eq!(nv12.row, 1584);
            assert!(nv12.nv12);

            let rgba = PreparedExtent::for_resize(output, false, &limits).unwrap();
            assert_eq!(rgba.size, [1584, 890]);
            assert_eq!(rgba.row, 6400);
            assert_eq!(rgba.frame_bytes, 6400 * 890);
            assert!(!rgba.nv12);
        }

        #[test]
        fn recording_layout_rejects_unsupported_resources() {
            let mut limits = wgpu::Limits::default();
            assert!(PreparedExtent::for_resize([0, 1080], true, &limits).is_err());
            assert!(PreparedExtent::for_resize([u32::MAX, 1080], true, &limits).is_err());
            limits.max_storage_buffer_binding_size = 1;
            assert!(PreparedExtent::for_resize([1920, 1080], true, &limits).is_err());
            assert!(PreparedExtent::for_resize([1920, 1080], false, &limits).is_ok());
            limits.max_buffer_size = 1;
            assert!(PreparedExtent::for_resize([1920, 1080], false, &limits).is_err());
        }

        fn env_of(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
            move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
        }

        #[test]
        fn default_is_auto_nvenc_with_user_set_x264_fallback() {
            let o = resolve(&Cli::default(), &|_| None).unwrap();
            assert_eq!(o.encoder, "auto");
            let (name, a) = encoder_args(&o).unwrap();
            assert_eq!(name, "hevc_nvenc");
            assert_eq!(a, ["-c:v", "hevc_nvenc", "-preset", "p5", "-tune", "hq", "-rc", "vbr", "-cq", "26", "-b:v", "0", "-spatial-aq", "1", "-tag:v", "hvc1"]);
            let (name, a) = encoder_args(&super::fallback_opts(&o)).unwrap();
            assert_eq!(name, "libx264", "hevc26: software HEVC does not keep 4K60 frames, the fallback is H.264");
            assert_eq!(a, ["-c:v", "libx264", "-preset", "veryfast", "-crf", "26", "-pix_fmt", "yuv420p"], "swpreset: unset preset -> veryfast");
            assert!(!super::fallback_note(&o).is_empty());
            // An H.264 choice keeps H.264 NVENC and its own fallback.
            let h264 = resolve(&Cli { codec: Some("h264".into()), ..Default::default() }, &|_| None).unwrap();
            assert_eq!(encoder_args(&h264).unwrap().1[1], "h264_nvenc");
            assert_eq!(encoder_args(&super::fallback_opts(&h264)).unwrap().1[1], "libx264");
            assert!(super::fallback_note(&h264).is_empty());
            assert_eq!(o.from, [
                "codec=h265 (default)",
                "encoder=auto (default: nvenc when available, else sw)",
                "crf=26 (default)",
                "preset=medium (default: NVENC p5, libx264/libx265 veryfast)",
            ]);
            assert!(o.audio && o.audio_bitrate == 192_000 && !o.offline && o.fps == 60);
            // An explicit software choice gives the codec's software encoder (command line and environment):
            // the default codec HEVC -> libx265 (chosen, so no fallback rule applies).
            for o in [resolve(&Cli { encoder: Some("sw".into()), ..Default::default() }, &|_| None).unwrap(), resolve(&Cli::default(), &env_of(&[("D2R_RECORD_ENCODER", "sw")])).unwrap()] {
                assert_eq!(encoder_args(&o).unwrap().1, ["-c:v", "libx265", "-preset", "veryfast", "-crf", "26", "-pix_fmt", "yuv420p", "-tag:v", "hvc1"]);
            }
            let x264 = resolve(&Cli { encoder: Some("sw".into()), codec: Some("h264".into()), ..Default::default() }, &|_| None).unwrap();
            assert_eq!(encoder_args(&x264).unwrap().1, ["-c:v", "libx264", "-preset", "veryfast", "-crf", "26", "-pix_fmt", "yuv420p"]);
            // An explicit preset from the command line or environment wins, even for medium.
            for o in [
                resolve(&Cli { encoder: Some("sw".into()), codec: Some("h264".into()), preset: Some("medium".into()), ..Default::default() }, &|_| None).unwrap(),
                resolve(&Cli::default(), &env_of(&[("D2R_RECORD_ENCODER", "sw"), ("D2R_RECORD_CODEC", "h264"), ("D2R_RECORD_PRESET", "medium")])).unwrap(),
            ] {
                assert!(o.preset_set);
                assert_eq!(encoder_args(&o).unwrap().1, ["-c:v", "libx264", "-preset", "medium", "-crf", "26", "-pix_fmt", "yuv420p"]);
                assert_eq!(encoder_args(&super::fallback_opts(&super::Opts { encoder: "auto".into(), ..o.clone() })).unwrap().1[3], "medium");
            }
            // NVENC keeps p5 for the unset preset.
            assert_eq!(encoder_args(&resolve(&Cli::default(), &|_| None).unwrap()).unwrap().1[3], "p5");
            assert_eq!(super::encoder_kind("AUTO"), Some("auto"));
        }

        #[test]
        fn encoder_list_parsing() {
            let text = " V....D libx264              libx264 H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10 (codec h264)\n V....D h264_nvenc           NVIDIA NVENC H.264 encoder (codec h264)\n";
            assert!(super::encoders_list_has(text, "h264_nvenc") && super::encoders_list_has(text, "libx264"));
            assert!(!super::encoders_list_has(text, "hevc_nvenc") && !super::encoders_list_has(text, "nvenc"));
        }

        #[test]
        fn command_line_wins_over_environment() {
            let env = env_of(&[("D2R_RECORD_CODEC", "h265"), ("D2R_RECORD_ENCODER", "nvenc"), ("D2R_RECORD_CRF", "24"), ("D2R_RECORD_PRESET", "slow")]);
            let o = resolve(&Cli::default(), &env).unwrap();
            assert_eq!(encoder_args(&o).unwrap().1, ["-c:v", "hevc_nvenc", "-preset", "p6", "-tune", "hq", "-rc", "vbr", "-cq", "24", "-b:v", "0", "-spatial-aq", "1", "-tag:v", "hvc1"]);
            let cli = Cli { codec: Some("h264".into()), crf: Some(20), ..Default::default() };
            let o = resolve(&cli, &env).unwrap();
            assert_eq!(encoder_args(&o).unwrap().1, ["-c:v", "h264_nvenc", "-preset", "p6", "-tune", "hq", "-rc", "vbr", "-cq", "20", "-b:v", "0", "-spatial-aq", "1"]);
            assert!(o.from.contains(&"codec=h264 (command line)".to_string()) && o.from.contains(&"encoder=nvenc (D2R_RECORD_ENCODER)".to_string()), "{:?}", o.from);
        }

        #[test]
        fn codecs_encoders_raw_args_and_errors() {
            let sw = |c: &str, p: &str| {
                let o = resolve(&Cli { codec: Some(c.into()), encoder: Some("sw".into()), preset: Some(p.into()), ..Default::default() }, &|_| None).unwrap();
                encoder_args(&o)
            };
            assert_eq!(sw("h265", "medium").unwrap().1, ["-c:v", "libx265", "-preset", "medium", "-crf", "26", "-pix_fmt", "yuv420p", "-tag:v", "hvc1"]);
            assert_eq!(sw("av1", "8").unwrap().1, ["-c:v", "libsvtav1", "-preset", "8", "-crf", "26", "-pix_fmt", "yuv420p"]);
            assert!(sw("av1", "medium").is_err());
            let nv = |p: &str| encoder_args(&resolve(&Cli { encoder: Some("nvenc".into()), preset: Some(p.into()), ..Default::default() }, &|_| None).unwrap());
            assert_eq!(nv("medium").unwrap().1[3], "p5");
            assert_eq!(nv("p2").unwrap().1[3], "p2");
            assert!(nv("bogus").is_err());
            assert!(resolve(&Cli::default(), &env_of(&[("D2R_RECORD_CODEC", "vp9")])).is_err());
            assert!(resolve(&Cli::default(), &env_of(&[("D2R_RECORD_CRF", "99")])).is_err());
            let raw = resolve(&Cli::default(), &env_of(&[("D2R_RECORD_FFMPEG_ARGS", "-c:v libx264 -preset slow -crf 16 -x264-params \"aq-mode=3:psy-rd=1.0\"")])).unwrap();
            let (name, a) = encoder_args(&raw).unwrap();
            assert_eq!(name, "libx264");
            assert_eq!(a, ["-c:v", "libx264", "-preset", "slow", "-crf", "16", "-x264-params", "aq-mode=3:psy-rd=1.0"]);
            assert!(super::arg("--record-codec", Some("vp9")).is_err());
            assert!(super::arg("--record-encoder", Some("amf")).is_err());
            assert_eq!(super::bitrate("192k"), Some(192_000));
            assert_eq!(super::bitrate("256"), Some(256_000));
        }

        #[test]
        fn ffmpeg_lookup_env_then_exe_dir_then_path() {
            let root = std::env::temp_dir().join(format!("record-lookup-{}", std::process::id()));
            let (e, x, p) = (root.join("env"), root.join("exe"), root.join("path"));
            for d in [&e, &x, &p] {
                std::fs::create_dir_all(d).unwrap();
                std::fs::write(d.join("ffmpeg.exe"), b"").unwrap();
            }
            let path = std::env::join_paths([&p]).unwrap();
            assert_eq!(find_ffmpeg_in(Some(e.join("ffmpeg.exe")), Some(x.clone()), Some(path.clone())), Some(e.join("ffmpeg.exe")));
            assert_eq!(find_ffmpeg_in(None, Some(x.clone()), Some(path.clone())), Some(x.join("ffmpeg.exe")));
            assert_eq!(find_ffmpeg_in(None, Some(root.join("none")), Some(path.clone())), Some(p.join("ffmpeg.exe")));
            // D2R_FFMPEG set to a missing file: no fallback (the user named one).
            assert_eq!(find_ffmpeg_in(Some(root.join("missing.exe")), Some(x.clone()), Some(path)), None);
            let _ = std::fs::remove_dir_all(&root);
        }

        /// The Windows search order on a fake tree (every place holds an ffmpeg.exe; each is
        /// removed in turn and the next place must win), the unpacked-build and WinGet package layouts,
        /// and the K block listing the places when none is left.
        #[test]
        fn ffpath_search_order_on_a_fake_tree() {
            use super::{Places, ffmpeg_missing_block, search_ffmpeg};
            let root = std::env::temp_dir().join(format!("record-ffpath-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let up = root.join("Downloads");
            let pkg = up.join("D2RVS play 51");
            let bin = pkg.join("bin");
            let lad = root.join("LocalAppData");
            let files = [
                bin.join("ffmpeg.exe"),
                root.join("path1").join("ffmpeg.exe"),
                lad.join("Microsoft").join("WinGet").join("Links").join("ffmpeg.exe"),
                lad.join("Microsoft").join("WinGet").join("Packages").join("Gyan.FFmpeg_Microsoft.Winget.Source_8wekyb3d8bbwe").join("ffmpeg-7.1-full_build").join("bin").join("ffmpeg.exe"),
                root.join("scoop").join("shims").join("ffmpeg.exe"),
                root.join("choco").join("bin").join("ffmpeg.exe"),
                root.join("ProgramFiles").join("ffmpeg").join("bin").join("ffmpeg.exe"),
                pkg.join("ffmpeg.exe"),
                pkg.join("ffmpeg-7.1-essentials_build").join("bin").join("ffmpeg.exe"),
                up.join("ffmpeg-master-latest-win64-gpl").join("bin").join("ffmpeg.exe"),
            ];
            let labels = ["beside the viewer", "PATH", "WinGet links", "WinGet packages", "scoop shims", "chocolatey bin", "ProgramFiles", "the package folder", "the package folder", "the package folder's parent"];
            for f in &files {
                std::fs::create_dir_all(f.parent().unwrap()).unwrap();
                std::fs::write(f, b"").unwrap();
            }
            std::fs::create_dir_all(bin.join("ffmpeg-not-a-file.exe")).unwrap();
            let pl = Places {
                env: None,
                exe_dir: Some(bin.clone()),
                path: Some(std::env::join_paths([root.join("empty"), root.join("path1")]).unwrap()),
                local_appdata: Some(lad.clone()),
                scoop: Some(root.join("scoop")),
                choco: Some(root.join("choco")),
                roots: vec![root.join("ProgramFiles")],
            };
            for (i, f) in files.iter().enumerate() {
                let (hit, _) = search_ffmpeg(&pl);
                let (got, place) = hit.unwrap_or_else(|| panic!("step {i}: nothing found"));
                assert_eq!(&got, f, "step {i}");
                assert!(place.contains(labels[i]), "step {i}: {place}");
                std::fs::remove_file(f).unwrap();
            }
            let (hit, searched) = search_ffmpeg(&pl);
            assert!(hit.is_none());
            assert_eq!(searched[0], "D2R_FFMPEG: not set");
            assert!(searched.iter().any(|s| s.starts_with("WinGet links")) && searched.iter().any(|s| s.starts_with("PATH (2 folders)")), "{searched:?}");
            let block = ffmpeg_missing_block(&searched, Some(&bin));
            assert!(block.starts_with("906 RECORD: recording unavailable") && block.contains("winget install ffmpeg") && block.contains(&bin.display().to_string()), "{block}");
            // D2R_FFMPEG names the only place.
            std::fs::write(&files[0], b"").unwrap();
            let named = Places { env: Some(root.join("missing.exe")), ..pl.clone() };
            assert!(search_ffmpeg(&named).0.is_none(), "D2R_FFMPEG set to a missing file: no fallback");
            let _ = std::fs::remove_dir_all(&root);
        }

        /// Tests that require libx264 use the bundled GPL ffmpeg because a PATH build may lack it.
        /// Search `D2R_FFMPEG` (explicit, no fallback), else
        /// `ffmpeg.exe` beside the test exe, else the host bundle the test zips take it from
        /// (`%USERPROFILE%/.cache/d2r-tools/ffmpeg-gpl/<newest version>/ffmpeg.exe`). PATH is not
        /// searched. None (with a SKIP line saying why) when there is none or it lists no libx264.
        fn bundled_ffmpeg_with_x264(test: &str) -> Option<std::path::PathBuf> {
            let explicit = std::env::var_os("D2R_FFMPEG").map(std::path::PathBuf::from);
            let beside = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("ffmpeg.exe"))).filter(|p| p.is_file());
            let host = || {
                let root = std::path::PathBuf::from(std::env::var_os("USERPROFILE")?).join(".cache").join("d2r-tools").join("ffmpeg-gpl");
                let mut v: Vec<_> = std::fs::read_dir(root).ok()?.filter_map(|e| e.ok()).map(|e| e.path().join("ffmpeg.exe")).filter(|p| p.is_file()).collect();
                v.sort();
                v.pop()
            };
            let found = match explicit {
                // A named ffmpeg is the only one tried (as the viewer's lookup: no fallback).
                Some(p) => p.is_file().then_some(p),
                None => beside.or_else(host),
            };
            let Some(ff) = found else {
                eprintln!("SKIP {test}: no bundled GPL ffmpeg (D2R_FFMPEG, ffmpeg.exe beside the test exe, %USERPROFILE%/.cache/d2r-tools/ffmpeg-gpl/<version>/ffmpeg.exe); the ffmpeg on PATH is not used");
                return None;
            };
            let list = super::no_window(&mut std::process::Command::new(&ff)).args(["-hide_banner", "-encoders"]).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output();
            if !list.is_ok_and(|o| super::encoders_list_has(&String::from_utf8_lossy(&o.stdout), "libx264")) {
                eprintln!("SKIP {test}: {} lists no libx264 (not the bundled GPL build); set D2R_FFMPEG to the bundled ffmpeg.exe", ff.display());
                return None;
            }
            eprintln!("{test}: ffmpeg {}", ff.display());
            Some(ff)
        }

        /// Video at 60 fps plus a 48 kHz stereo PCM track with one dropped block (filled with
        /// silence) must come out as AAC + video of the right length (CPU encoders only).
        /// The auto probe against the real ffmpeg, CPU only: a listed software encoder passes the
        /// test encode; an unlisted name and a bad option fail with a reason (no GPU needed).
        #[test]
        fn auto_probe_against_real_ffmpeg() {
            let Some(ff) = bundled_ffmpeg_with_x264("auto_probe_against_real_ffmpeg") else { return };
            let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
            assert_eq!(super::probe_auto(&ff, "libx264", &s(&["-c:v", "libx264", "-preset", "medium", "-crf", "18"])), Ok(()));
            let e = super::probe_auto(&ff, "h264_bogus", &s(&["-c:v", "h264_bogus"])).unwrap_err();
            assert!(e.contains("not in this ffmpeg's encoder list"), "{e}");
            let e = super::probe_auto(&ff, "libx264", &s(&["-c:v", "libx264", "-no-such-option", "1"])).unwrap_err();
            assert!(e.contains("test encode failed"), "{e}");
        }

        #[test]
        fn audio_track_round_trip_through_ffmpeg() {
            let Some(ff) = super::find_ffmpeg() else { return };
            let (w, h, fps, rate) = (64u32, 36u32, 60u64, 48_000u32);
            let frame = (w * h * 3 / 2) as u64;
            let mut data = super::mkv::header(w, h, b"NV12", Some((rate, 2)));
            let mut t = super::AudioTrack::new(rate, 2, true);
            let origin = std::time::Instant::now();
            for k in 0..60u64 {
                data.extend(super::mkv::cluster(k * 1_000_000 / fps, frame));
                data.extend(std::iter::repeat_n(100u8, frame as usize));
                if k != 30 {
                    // 800 frames per video frame; block 30 is lost.
                    let pcm: Vec<f32> = (0..800 * 2).map(|i| ((k * 800 + i / 2) as f32 * 0.05).sin() * 0.2).collect();
                    assert!(t.write(&mut data, super::AudioBlock { first: 1000 + k * 800, pcm, at: origin }, origin));
                }
            }
            let r = t.report();
            assert_eq!(r["gap_frames_filled_with_silence"], 800);
            assert_eq!(r["frames"], 60 * 800);
            let dir = std::env::temp_dir().join(format!("record-audio-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let out = dir.join("a.mp4");
            let mut c = std::process::Command::new(&ff);
            super::no_window(&mut c);
            let mut child = c
                .args(["-hide_banner", "-loglevel", "error", "-f", "matroska", "-i", "pipe:0", "-c:v", "mpeg4", "-c:a", "aac", "-b:a", "192000", "-fps_mode", "cfr", "-r", "60", "-y"])
                .arg(&out)
                .stdin(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            use std::io::Write;
            child.stdin.take().unwrap().write_all(&data).unwrap();
            assert!(child.wait().unwrap().success());
            let mut p = std::process::Command::new(ff.with_file_name("ffprobe.exe"));
            super::no_window(&mut p);
            let probe = p.args(["-v", "error", "-show_entries", "stream=codec_name,sample_rate,channels,duration", "-of", "compact=p=0:nk=1"]).arg(&out).output().unwrap();
            let _ = std::fs::remove_dir_all(&dir);
            let text = String::from_utf8_lossy(&probe.stdout).to_string();
            let lines: Vec<&str> = text.lines().collect();
            assert!(lines.iter().any(|l| l.starts_with("mpeg4")), "{text}");
            let a = lines.iter().find(|l| l.starts_with("aac")).unwrap_or_else(|| panic!("{text}"));
            assert!(a.contains("|48000|2|"), "{a}");
            let dur: f64 = a.rsplit('|').next().unwrap().parse().unwrap();
            assert!((dur - 1.0).abs() < 0.05, "{a}");
        }

        #[test]
        fn mkv_vint_sizes_and_pipe_readable_by_ffmpeg() {
            assert_eq!(super::mkv::sizes_for_test(), vec![vec![0x80], vec![0xfe], vec![0x40, 0x7f], vec![0x10, 0xbd, 0xd8, 0x00]]);
            // CPU check with ffmpeg when it is available (D2R_FFMPEG or PATH): NV12 frames at 0, 1/60
            // and 4/60 s must come out as 5 frames at 60 fps.
            let Some(ff) = super::find_ffmpeg() else { return };
            let (w, h) = (64u32, 36u32);
            let frame = (w * h * 3 / 2) as u64;
            let mut data = super::mkv::header(w, h, b"NV12", None);
            for us in [0u64, 16_666, 66_666] {
                data.extend(super::mkv::cluster(us, frame));
                data.extend(std::iter::repeat_n(128u8, frame as usize));
            }
            let dir = std::env::temp_dir().join(format!("record-test-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let out = dir.join("t.mkv");
            let mut c = std::process::Command::new(&ff);
            super::no_window(&mut c);
            let mut child = c
                .args(["-hide_banner", "-loglevel", "error", "-f", "matroska", "-i", "pipe:0", "-fps_mode", "cfr", "-r", "60", "-c:v", "ffv1", "-y"])
                .arg(&out)
                .stdin(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            use std::io::Write;
            child.stdin.take().unwrap().write_all(&data).unwrap();
            assert!(child.wait().unwrap().success());
            let mut p = std::process::Command::new(ff.with_file_name("ffprobe.exe"));
            super::no_window(&mut p);
            let probe = p.args(["-v", "error", "-count_frames", "-show_entries", "stream=nb_read_frames", "-of", "csv=p=0"]).arg(&out).output().unwrap();
            let _ = std::fs::remove_dir_all(&dir);
            assert_eq!(String::from_utf8_lossy(&probe.stdout).trim(), "5");
        }
    }

    const NV12_WGSL: &str = r#"
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var<storage, read_write> dst: array<u32>;
struct P { w: u32, h: u32 }
@group(0) @binding(2) var<uniform> p: P;
fn luma(c: vec3<f32>) -> f32 { return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722)); }
fn byte(v: f32) -> u32 { return u32(clamp(round(v), 0.0, 255.0)); }
@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let x0 = id.x * 4u;
    let y0 = id.y * 2u;
    if (x0 >= p.w || y0 >= p.h) { return; }
    var c: array<vec3<f32>, 8>;
    for (var r = 0u; r < 2u; r++) {
        var packed = 0u;
        for (var i = 0u; i < 4u; i++) {
            let v = textureLoad(src, vec2<i32>(i32(x0 + i), i32(y0 + r)), 0).rgb;
            c[r * 4u + i] = v;
            packed |= byte(16.0 + 219.0 * luma(v)) << (8u * i);
        }
        dst[((y0 + r) * p.w + x0) / 4u] = packed;
    }
    var uv = 0u;
    for (var b = 0u; b < 2u; b++) {
        let a = 0.25 * (c[2u * b] + c[2u * b + 1u] + c[4u + 2u * b] + c[5u + 2u * b]);
        let y = luma(a);
        uv |= byte(128.0 + 224.0 * (a.b - y) / 1.8556) << (16u * b);
        uv |= byte(128.0 + 224.0 * (a.r - y) / 1.5748) << (16u * b + 8u);
    }
    dst[(p.w * p.h + (y0 / 2u) * p.w + x0) / 4u] = uv;
}
"#;

    impl Gpu {
        fn new(device: &wgpu::Device, size: [u32; 2]) -> Self {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("record capture"),
                size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
                texture_binding_view_dimension: None,
                view_formats: &[],
            });
            let bytes = size[0] as u64 * size[1] as u64 * 3 / 2;
            let nv12 = device.create_buffer(&wgpu::BufferDescriptor { label: Some("record nv12"), size: bytes, usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC, mapped_at_creation: false });
            let params = device.create_buffer(&wgpu::BufferDescriptor { label: Some("record params"), size: 16, usage: wgpu::BufferUsages::UNIFORM, mapped_at_creation: true });
            params.slice(..).get_mapped_range_mut().expect("mapped at creation").copy_from_slice(&[size[0].to_le_bytes(), size[1].to_le_bytes(), [0; 4], [0; 4]].concat());
            params.unmap();
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("record nv12"), source: wgpu::ShaderSource::Wgsl(NV12_WGSL.into()) });
            let pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor { label: Some("record nv12"), layout: None, module: &module, entry_point: Some("main"), compilation_options: Default::default(), cache: None });
            let view = tex.create_view(&Default::default());
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("record nv12"),
                layout: &pipe.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                    wgpu::BindGroupEntry { binding: 1, resource: nv12.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: params.as_entire_binding() },
                ],
            });
            Self { tex, nv12, bind, pipe }
        }
    }
}

/// Without the feature: no recorder; the `--record*` options say how to get one.
#[cfg(not(feature = "map-record"))]
mod imp {
    use std::path::Path;
    use std::time::Instant;
    pub const SURFACE_USAGE: wgpu::TextureUsages = wgpu::TextureUsages::empty();
    pub fn arg(flag: &str, _value: Option<&str>) -> Result<Option<usize>, String> {
        if flag.starts_with("--record") { Err(format!("{flag}: this build has no recorder (cargo feature map-record)")) } else { Ok(None) }
    }
    /// sound interface (no-ops without the recorder).
    pub fn audio_source(_rate: u32, _channels: u16) {}
    pub fn audio_wanted() -> Option<bool> {
        None
    }
    pub fn push_audio(_first_frame: u64, _pcm: &[f32]) {}
    pub struct PreparedExtent;
    pub struct Recorder;
    impl Recorder {
        pub fn new(_: &wgpu::Device, _: [u32; 2], _: &Path, _: Instant) -> Self {
            Self
        }
        pub fn start_if_asked(&mut self) {}
        pub fn recording(&self) -> bool {
            false
        }
        pub fn prepare_idle_extent(&self, _: [u32; 2]) -> Result<PreparedExtent, String> {
            Ok(PreparedExtent)
        }
        pub fn install_idle_extent(&mut self, _: PreparedExtent) {}
        pub fn dt(&self) -> Option<f64> {
            None
        }
        pub fn clock(&self, real: f32) -> f32 {
            real
        }
        pub fn toggle(&mut self) {
            println!("906 RECORD: this build has no recorder (cargo feature map-record)");
        }
        pub fn capture(&mut self, _: &wgpu::Device, _: &wgpu::Queue, _: &mut wgpu::CommandEncoder, _: &wgpu::Texture, _: &crate::win32::Window) {}
        pub fn finish(&mut self, _: &wgpu::Device, _: &Path) -> Option<serde_json::Value> {
            None
        }
        pub fn hud_line(&self) -> Option<String> {
            None
        }
    }
}
