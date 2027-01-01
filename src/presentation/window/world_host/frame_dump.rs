//! PNG dumps of the presented world frame for the unattended cast run (`crate::cast_script`).
//! The host's output texture is copied in the present callback and written after the frame. Dumping stalls that
//! frame until the copy is read back. Only frames that a script asked for are dumped.

use std::cell::RefCell;
use std::path::PathBuf;
use std::time::{Duration, Instant};

struct Pending {
    buffer: wgpu::Buffer,
    device: wgpu::Device,
    size: [u32; 2],
    row: u32,
    format: wgpu::TextureFormat,
    path: PathBuf,
}

#[derive(Default)]
struct Dumps {
    want: Vec<PathBuf>,
    pending: Option<Pending>,
}

thread_local! {
    static DUMPS: RefCell<Dumps> = RefCell::default();
}

/// Frames asked for by the script, one per presented frame, oldest first.
pub(in crate::presentation::window) fn ask(paths: Vec<PathBuf>) {
    DUMPS.with_borrow_mut(|d| d.want.extend(paths));
}

// A dump path whose file stem ends in `-ui` (`portal_script` hover frames) is
// taken from the swap image after the UI pass (`record_ui` in window.rs), so labels and the HUD are in it.
fn wants_ui(path: &std::path::Path) -> bool {
    path.file_stem().is_some_and(|s| s.to_string_lossy().ends_with("-ui"))
}

#[cfg(d2r_private_overlay)]
include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/presentation/window/world_host/_hook_frame_dump.rs"));

/// window.rs, after the UI is encoded into the swap image: copy it if a `-ui` dump is due.
pub(in crate::presentation::window) fn record_ui(device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder, texture: &wgpu::Texture) {
    if DUMPS.with_borrow(|d| d.want.first().is_some_and(|p| wants_ui(p))) {
        record_any(device, encoder, texture);
    }
}

/// window.rs, after the submit: write a pending `-ui` dump.
pub(in crate::presentation::window) fn finish_ui() {
    finish();
}

/// A copy recorded in this frame still waits for [`finish_ui`].
pub(in crate::presentation::window) fn dump_pending() -> bool {
    DUMPS.with_borrow(|d| d.pending.is_some())
}

/// True when a frame dump is queued for this frame and direct-to-swapchain final pass must be bypassed.
pub(super) fn due() -> bool {
    DUMPS.with_borrow(|d| !d.want.is_empty())
}

/// True when a non-`-ui` world frame dump is queued for the current frame.
pub(super) fn wants_world_dump() -> bool {
    DUMPS.with_borrow(|d| {
        d.pending.is_none() && d.want.first().is_some_and(|p| !wants_ui(p))
    })
}

/// In the present callback: copy `texture` if a dump is due.
pub(super) fn record(device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder, texture: &wgpu::Texture) {
    // `-ui` dumps wait for the UI pass.
    if DUMPS.with_borrow(|d| d.want.first().is_some_and(|p| wants_ui(p))) {
        return;
    }
    record_any(device, encoder, texture);
}

fn record_any(device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder, texture: &wgpu::Texture) {
    DUMPS.with_borrow_mut(|d| {
        if d.want.is_empty() || d.pending.is_some() {
            return;
        }
        let path = d.want.remove(0);
        if !texture.usage().contains(wgpu::TextureUsages::COPY_SRC) {
            eprintln!("cast script: frame {} not dumped (the world texture has no COPY_SRC)", path.display());
            return;
        }
        let (w, h) = (texture.width(), texture.height());
        let row = (w * 4).div_ceil(256) * 256;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("cast script frame dump"),
            size: u64::from(row) * u64::from(h),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo { buffer: &buffer, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) } },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        d.pending = Some(Pending { buffer, device: device.clone(), size: [w, h], row, format: texture.format(), path });
    });
}

/// After the frame was submitted: read the copy back and write the PNG.
pub(super) fn finish() {
    let Some(p) = DUMPS.with_borrow_mut(|d| d.pending.take()) else { return };
    crate::ui::DUMPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed); // clientload (spawn after-screen log)
    match save(&p) {
        Ok(()) => eprintln!("cast script: frame {}", p.path.display()),
        Err(e) => eprintln!("cast script: frame {} not dumped ({e})", p.path.display()),
    }
}

fn save(p: &Pending) -> Result<(), String> {
    let slice = p.buffer.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let _ = p.device.poll(wgpu::PollType::Poll);
        match rx.try_recv() {
            Ok(r) => break r.map_err(|e| e.to_string())?,
            Err(std::sync::mpsc::TryRecvError::Empty) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(1)),
            Err(e) => return Err(format!("read-back: {e:?}")),
        }
    }
    let [w, h] = p.size;
    let data = slice.get_mapped_range().map_err(|e| format!("read-back range: {e:?}"))?;
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for px in data[(y * p.row) as usize..][..(w * 4) as usize].chunks_exact(4) {
            match p.format {
                wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb => rgb.extend([px[0], px[1], px[2]]),
                wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb => rgb.extend([px[2], px[1], px[0]]),
                wgpu::TextureFormat::Rgb10a2Unorm => {
                    let v = u32::from_le_bytes([px[0], px[1], px[2], px[3]]);
                    rgb.extend([v & 1023, (v >> 10) & 1023, (v >> 20) & 1023].map(|c| (c >> 2) as u8));
                }
                f => return Err(format!("format {f:?} is not dumped")),
            }
        }
    }
    drop(data);
    p.buffer.unmap();
    // The PNG is encoded on a writer thread, so a dump every few frames (the motion strips) stalls the
    // window only for the read-back, not for the encode (about 0.7 s a 1920x1080 frame).
    let path = p.path.clone();
    std::thread::spawn(move || {
        let written = std::fs::File::create(&path).map_err(|e| e.to_string()).and_then(|file| {
            let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_compression(png::Compression::Fast);
            enc.write_header().and_then(|mut wr| wr.write_image_data(&rgb)).map_err(|e| e.to_string())
        });
        if let Err(e) = written {
            eprintln!("cast script: frame {} not written ({e})", path.display());
        }
    });
    Ok(())
}
